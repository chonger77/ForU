//! LSP（Language Server Protocol）stdio 客户端。
//!
//! 设计取舍：
//! - 只接 stdio 传输：语言服务器几乎都提供 stdio 模式，用户显式配置/启用后才使用；
//!   不监听端口，不扩大本机攻击面。
//! - 一条连接只服务一个（语言服务器, 工作区）组合；进程随客户端销毁自动回收。
//! - initialize 只协商能力，后续定义/引用/符号/悬浮都走同一条长连接，
//!   每次请求前把文件全文通过 didChange 同步，避免「磁盘已改、LSP 还看旧内容」。
//! - 诊断（publishDiagnostics）由后台通知写入缓存，工具读取缓存，不阻塞模型轮次。
//! - 服务器二进制不由本应用打包；配置里写 command/args，由用户自己安装并启用。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, oneshot};

use crate::error::{AppError, AppResult};
use crate::infra::workspace::Workspace;

const CONFIG_FILE: &str = "lsp_servers.json";
const PROTOCOL_VERSION: &str = "3.17";
const REQUEST_TIMEOUT_SECS: u64 = 25;
const DIAG_WAIT_MS: u64 = 400;
const MAX_CONFIG_ENTRIES: usize = 32;
const MAX_DIAGNOSTICS: usize = 300;
const MAX_TEXT_CHARS: usize = 12_000;

static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();
static CLIENTS: OnceLock<Mutex<HashMap<String, LspClient>>> = OnceLock::new();
static DIAGNOSTICS: OnceLock<Mutex<HashMap<String, Vec<Value>>>> = OnceLock::new();
static STATUSES: OnceLock<Mutex<Vec<LspServerStatus>>> = OnceLock::new();

fn data_dir() -> PathBuf {
    DATA_DIR
        .get()
        .cloned()
        .or_else(|| dirs::home_dir().map(|home| home.join(".foru")))
        .unwrap_or_else(std::env::temp_dir)
}

pub fn set_data_dir(path: &Path) {
    let _ = DATA_DIR.set(path.to_path_buf());
}

fn clients() -> &'static Mutex<HashMap<String, LspClient>> {
    CLIENTS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn diagnostics() -> &'static Mutex<HashMap<String, Vec<Value>>> {
    DIAGNOSTICS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn statuses() -> &'static Mutex<Vec<LspServerStatus>> {
    STATUSES.get_or_init(|| Mutex::new(Vec::new()))
}

pub fn config_path() -> PathBuf {
    data_dir().join(CONFIG_FILE)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LspServerConfig {
    pub name: String,
    /// 语言 id 列表：rust / typescript / python / go / c / cpp 等。
    pub language_ids: Vec<String>,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_enabled() -> bool {
    true
}

impl LspServerConfig {
    pub fn validate(&self) -> Result<(), String> {
        let name = self.name.trim();
        if name.is_empty() || name.len() > 40 || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
            return Err("服务器名称只能包含字母、数字、下划线和短横线，且不超过 40 字符".into());
        }
        if self.command.trim().is_empty() {
            return Err("启动命令不能为空".into());
        }
        if self.language_ids.is_empty() || self.language_ids.len() > 32 {
            return Err("请填写 1-32 个语言 id".into());
        }
        if self.args.len() > 64 {
            return Err("启动参数过多（上限 64 项）".into());
        }
        Ok(())
    }

    fn supports(&self, language: &str) -> bool {
        self.language_ids
            .iter()
            .any(|id| id.eq_ignore_ascii_case(language))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LspServerStatus {
    pub name: String,
    pub enabled: bool,
    pub ok: bool,
    pub languages: Vec<String>,
    pub error: String,
}

/// 首次运行时给出常见语言服务器的模板；不自动写盘，用户保存后才生效。
pub fn default_configs() -> Vec<LspServerConfig> {
    let server = |name: &str, command: &str, args: &[&str], langs: &[&str]| LspServerConfig {
        name: name.to_string(),
        language_ids: langs.iter().map(|item| item.to_string()).collect(),
        command: command.to_string(),
        args: args.iter().map(|item| item.to_string()).collect(),
        enabled: true,
    };
    vec![
        server("rust", "rust-analyzer", &[], &["rust"]),
        server(
            "typescript",
            "typescript-language-server",
            &["--stdio"],
            &["typescript", "typescriptreact", "javascript", "javascriptreact"],
        ),
        server("python", "pyright", &["--langserver"], &["python"]),
        server("go", "gopls", &[], &["go"]),
        server("cpp", "clangd", &[], &["c", "cpp", "objc", "objccpp"]),
    ]
}

pub fn load_config() -> AppResult<Vec<LspServerConfig>> {
    let path = config_path();
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(default_configs());
    };
    let servers: Vec<LspServerConfig> = serde_json::from_str(&text)
        .map_err(|e| AppError::Config(format!("LSP 配置格式无效：{e}")))?;
    if servers.len() > MAX_CONFIG_ENTRIES {
        return Err(AppError::Config("LSP 服务器数量过多（上限 32）".into()));
    }
    for server in &servers {
        server
            .validate()
            .map_err(|e| AppError::Config(format!("服务器 {}：{e}", server.name)))?;
    }
    Ok(servers)
}

pub fn save_config(servers: &[LspServerConfig]) -> AppResult<()> {
    if servers.len() > MAX_CONFIG_ENTRIES {
        return Err(AppError::Config("LSP 服务器数量过多（上限 32）".into()));
    }
    let mut names = HashSet::new();
    for server in servers {
        server
            .validate()
            .map_err(|e| AppError::Config(format!("服务器 {}：{e}", server.name)))?;
        if !names.insert(server.name.trim().to_ascii_lowercase()) {
            return Err(AppError::Config(format!("服务器名称重复：{}", server.name)));
        }
    }
    let path = config_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| AppError::Io(format!("创建配置目录失败：{e}")))?;
    }
    let text = serde_json::to_string_pretty(servers)
        .map_err(|e| AppError::Config(format!("序列化 LSP 配置失败：{e}")))?;
    std::fs::write(&path, text).map_err(|e| AppError::Io(format!("写入 LSP 配置失败：{e}")))
}

/// 语言 id 推断。覆盖产品主要目标语言；未知扩展名返回空串。
pub fn infer_language(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "rs" => "rust",
        "ts" => "typescript",
        "tsx" => "typescriptreact",
        "js" | "mjs" | "cjs" => "javascript",
        "jsx" => "javascriptreact",
        "py" | "pyi" => "python",
        "go" => "go",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hpp" | "hh" => "cpp",
        "m" | "mm" => "objc",
        "java" => "java",
        "kt" | "kts" => "kotlin",
        "swift" => "swift",
        "cs" => "csharp",
        "php" => "php",
        "rb" => "ruby",
        "vue" => "vue",
        "svelte" => "svelte",
        "html" | "htm" => "html",
        "css" | "scss" | "less" => "css",
        "json" => "json",
        "yaml" | "yml" => "yaml",
        "md" => "markdown",
        "sql" => "sql",
        "sh" | "bash" | "zsh" => "shellscript",
        _ => "",
    }
}

/// 把本地路径换成 LSP 要求的 file URI。手工编码而非引入 url 依赖：
/// 逐段编码即可正确处理空格、中文与 # 等字符。
pub fn path_to_uri(path: &Path) -> String {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")).join(path)
    };
    let mut raw = absolute.to_string_lossy().replace('\\', "/");
    if let Some(rest) = raw.strip_prefix("//?/") {
        raw = rest.to_string();
    }
    // Windows 盘符：/C:/Users/... 是 LSP 客户端的常见写法。
    if raw.as_bytes().get(1) == Some(&b':') {
        raw.insert(0, '/');
    }
    let encoded = raw
        .split('/')
        .map(|part| {
            if part.is_empty() || part == ":" {
                part.to_string()
            } else {
                urlencoding::encode(part).into_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("/");
    format!("file://{encoded}")
}

/// URI 反解为本地路径（只处理 file scheme）。
pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let raw = uri.strip_prefix("file://")?;
    let decoded = urlencoding::decode(raw).ok()?;
    let mut text = decoded.replace('\\', "/");
    if text.starts_with("/") && text.as_bytes().get(2) == Some(&b':') {
        text.remove(0);
    }
    Some(PathBuf::from(text))
}

fn display_uri(uri: &str) -> String {
    uri_to_path(uri)
        .map(|path| path.to_string_lossy().to_string())
        .unwrap_or_else(|| uri.to_string())
}

/// 解析 LSP 帧头：返回 (帧总长, body 起点)。找不到完整帧头时返回 None。
fn parse_frame(buffer: &[u8]) -> Option<(usize, usize)> {
    let separator = buffer.windows(4).position(|window| window == b"\r\n\r\n")?;
    let header = std::str::from_utf8(&buffer[..separator]).ok()?;
    let mut length = None;
    for line in header.split("\r\n") {
        let mut parts = line.splitn(2, ':');
        let key = parts.next().unwrap_or("").trim().to_ascii_lowercase();
        let value = parts.next().unwrap_or("").trim();
        if key == "content-length" {
            length = value.parse::<usize>().ok();
        }
    }
    let len = length?;
    if len > 16 * 1024 * 1024 {
        return None;
    }
    let body_start = separator + 4;
    let total = body_start.checked_add(len)?;
    if buffer.len() < total {
        return None;
    }
    Some((total, body_start))
}

struct LspClient {
    _child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    next_id: u64,
    pending: ArcPending,
    opened: HashSet<String>,
}

type ArcPending = std::sync::Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>;

impl LspClient {
    async fn spawn(config: &LspServerConfig, _root: &Path) -> AppResult<Self> {
        let mut child = tokio::process::Command::new(&config.command)
            .args(&config.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| {
                AppError::Engine(format!(
                    "启动 LSP 服务器 {} 失败：{e}（命令：{}）。请先安装并在设置里配置正确路径",
                    config.name, config.command
                ))
            })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| AppError::Engine("LSP 服务器没有可写 stdin".into()))?;
        let pending: ArcPending = std::sync::Arc::new(Mutex::new(HashMap::new()));
        Ok(Self {
            _child: child,
            stdin,
            next_id: 1,
            pending,
            opened: HashSet::new(),
        })
    }

    async fn notify(&mut self, method: &str, params: Value) -> AppResult<()> {
        self.write(&json!({"jsonrpc":"2.0","method":method,"params":params}))
            .await
    }

    async fn write(&mut self, value: &Value) -> AppResult<()> {
        let body = serde_json::to_vec(value)
            .map_err(|e| AppError::Config(format!("LSP 请求序列化失败：{e}")))?;
        let header = format!("Content-Length: {}\r\n\r\n", body.len());
        self.stdin
            .write_all(header.as_bytes())
            .await
            .map_err(|e| AppError::Engine(format!("写入 LSP 请求失败：{e}")))?;
        self.stdin
            .write_all(&body)
            .await
            .map_err(|e| AppError::Engine(format!("写入 LSP 请求失败：{e}")))?;
        self.stdin
            .flush()
            .await
            .map_err(|e| AppError::Engine(format!("刷新 LSP 请求失败：{e}")))?;
        Ok(())
    }

    async fn request_raw(&mut self, method: &str, params: Value) -> AppResult<Value> {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);
        let outcome = async {
            self.write(&json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": method,
                "params": params,
            }))
            .await?;
            match tokio::time::timeout(Duration::from_secs(REQUEST_TIMEOUT_SECS), rx).await {
                Ok(Ok(value)) => Ok(value),
                Ok(Err(_)) => Err(AppError::Engine(format!("LSP 服务器在执行 {method} 时提前退出"))),
                Err(_) => Err(AppError::Engine(format!("LSP {method} 超过 {REQUEST_TIMEOUT_SECS} 秒未响应"))),
            }
        }
        .await;
        if outcome.is_err() {
            self.pending.lock().await.remove(&id);
        }
        let value = outcome?;
        if let Some(error) = value.get("error") {
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("未知错误");
            return Err(AppError::Engine(format!("LSP {method} 失败：{message}")));
        }
        Ok(value.get("result").cloned().unwrap_or(Value::Null))
    }

    async fn initialize(&mut self, root: &Path) -> AppResult<()> {
        let uri = path_to_uri(root);
        self.request_raw(
            "initialize",
            json!({
                "processId": std::process::id(),
                "protocolVersion": PROTOCOL_VERSION,
                "rootUri": uri,
                "rootPath": root.to_string_lossy(),
                "capabilities": {
                    "textDocument": {
                        "synchronization": { "dynamicRegistration": false, "didSave": true },
                        "definition": { "linkSupport": true },
                        "references": {},
                        "hover": { "contentFormat": ["markdown", "plaintext"] },
                        "documentSymbol": { "hierarchicalDocumentSymbolSupport": true },
                        "publishDiagnostics": { "relatedInformation": false }
                    },
                    "workspace": { "workspaceFolders": true, "symbol": {} }
                },
                "workspaceFolders": [{ "uri": uri, "name": "workspace" }],
                "clientInfo": { "name": "ForU", "version": "1.0.0" },
            }),
        )
        .await?;
        self.notify("initialized", json!({})).await
    }
}

async fn reader_loop(
    stdout: tokio::process::ChildStdout,
    pending: ArcPending,
) {
    let mut reader = BufReader::new(stdout);
    let mut buffer: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        if let Some((total, body_start)) = parse_frame(&buffer) {
            let body: Vec<u8> = buffer[body_start..total].to_vec();
            buffer.drain(..total);
            match serde_json::from_slice::<Value>(&body) {
                Ok(value) => dispatch_message(&value, &pending).await,
                Err(_) => continue,
            }
            continue;
        }
        match reader.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => buffer.extend_from_slice(&chunk[..n]),
            Err(_) => break,
        }
    }
    // 进程退出时唤醒所有等待者，避免请求白等到超时。
    pending.lock().await.clear();
}

async fn dispatch_message(value: &Value, pending: &ArcPending) {
    if let Some(id) = value.get("id").and_then(Value::as_u64) {
        if let Some(tx) = pending.lock().await.remove(&id) {
            let _ = tx.send(value.clone());
        }
        return;
    }
    let method = value.get("method").and_then(Value::as_str).unwrap_or("");
    if method == "textDocument/publishDiagnostics" {
        let uri = value
            .pointer("/params/uri")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if uri.is_empty() {
            return;
        }
        let list = value
            .pointer("/params/diagnostics")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut normalized = Vec::new();
        for item in list.into_iter().take(MAX_DIAGNOSTICS) {
            let mut entry = item;
            if let Some(obj) = entry.as_object_mut() {
                obj.insert("uri".to_string(), json!(uri));
            }
            normalized.push(entry);
        }
        diagnostics().lock().await.insert(uri, normalized);
    }
}

fn client_key(name: &str, root: &Path) -> String {
    format!("{}@{}", name, root.to_string_lossy())
}

async fn ensure_client(config: &LspServerConfig, root: &Path) -> AppResult<String> {
    let key = client_key(&config.name, root);
    let mut map = clients().lock().await;
    if !map.contains_key(&key) {
        let mut client = LspClient::spawn(config, root).await?;
        let pending = client.pending.clone();
        let stdout = client._child.stdout.take();
        if let Some(stdout) = stdout {
            tokio::spawn(reader_loop(stdout, pending));
        }
        if let Err(error) = client.initialize(root).await {
            map.remove(&key);
            return Err(error);
        }
        map.insert(key.clone(), client);
    }
    Ok(key)
}

async fn drop_client(key: &str) {
    clients().lock().await.remove(key);
}

fn select_server<'a>(servers: &'a [LspServerConfig], language: &str) -> Option<&'a LspServerConfig> {
    servers
        .iter()
        .find(|server| server.enabled && server.supports(language))
}

/// 每次查询前同步全文。服务器可能已经打开过该文档（比如上一轮对话），
/// 但磁盘内容可能已被用户或另一个任务改过，所以统一用 didChange 覆盖。
async fn sync_document(
    client: &mut LspClient,
    ws: &Workspace,
    rel: &str,
) -> AppResult<(String, String)> {
    let abs = ws.resolve(rel)?;
    if !abs.is_file() {
        return Err(AppError::Config(format!("文件不存在：{rel}")));
    }
    let text = tokio::fs::read_to_string(&abs)
        .await
        .map_err(|e| AppError::Config(format!("读取文件失败：{rel}：{e}")))?;
    let uri = path_to_uri(&abs);
    let version = 1u64;
    if client.opened.contains(&uri) {
        client
            .notify(
                "textDocument/didChange",
                json!({
                    "textDocument": { "uri": uri, "version": version },
                    "contentChanges": [{ "text": text }]
                }),
            )
            .await?;
    } else {
        client
            .notify(
                "textDocument/didOpen",
                json!({
                    "textDocument": {
                        "uri": uri,
                        "languageId": infer_language(&abs),
                        "version": version,
                        "text": text,
                    }
                }),
            )
            .await?;
        client.opened.insert(uri.clone());
    }
    Ok((uri, text))
}

fn position_args(args: &Value, uri: &str) -> AppResult<Value> {
    let line = args
        .get("line")
        .and_then(Value::as_u64)
        .ok_or_else(|| AppError::Config("line 必须是 0 起始的行号".into()))?;
    let character = args
        .get("character")
        .and_then(Value::as_u64)
        .ok_or_else(|| AppError::Config("character 必须是 0 起始的列号".into()))?;
    Ok(json!({
        "textDocument": { "uri": uri },
        "position": { "line": line, "character": character },
    }))
}

fn locations_from_value(value: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    let mut push = |location: &Value| {
        let uri = location
            .get("uri")
            .or_else(|| location.get("targetUri"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let range = location
            .get("range")
            .or_else(|| location.get("targetSelectionRange"));
        let (line, character) = range
            .and_then(|r| r.get("start"))
            .map(|p| {
                (
                    p.get("line").and_then(Value::as_u64).unwrap_or(0),
                    p.get("character").and_then(Value::as_u64).unwrap_or(0),
                )
            })
            .unwrap_or((0, 0));
        if uri.is_empty() {
            return;
        }
        out.push(json!({
            "path": display_uri(uri),
            "uri": uri,
            "line": line + 1,
            "character": character + 1,
        }));
    };
    match value {
        Value::Array(items) => {
            for item in items.iter().take(MAX_DIAGNOSTICS) {
                if item.get("targetUri").is_some() {
                    push(item);
                } else if let Some(location) = item.get("location") {
                    push(location);
                } else {
                    push(item);
                }
            }
        }
        Value::Object(_) => push(value),
        _ => {}
    }
    out
}

fn symbols_from_value(value: &Value, container: &str, out: &mut Vec<Value>) {
    let Some(items) = value.as_array() else { return };
    for item in items.iter().take(MAX_DIAGNOSTICS) {
        let name = item.get("name").and_then(Value::as_str).unwrap_or("");
        if name.is_empty() {
            continue;
        }
        let range = item
            .get("range")
            .or_else(|| item.get("location").and_then(|location| location.get("range")));
        let line = range
            .and_then(|r| r.get("start"))
            .and_then(|p| p.get("line"))
            .and_then(Value::as_u64)
            .map(|v| v + 1);
        out.push(json!({
            "name": name,
            "kind": item.get("kind").and_then(Value::as_u64).unwrap_or(0),
            "line": line,
            "detail": item.get("detail").and_then(Value::as_str).unwrap_or(""),
            "container": container,
        }));
        if let Some(children) = item.get("children").and_then(Value::as_array) {
            symbols_from_value(&Value::Array(children.clone()), name, out);
        }
    }
}

fn hover_text(value: &Value) -> String {
    let contents = value.get("contents");
    match contents {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Object(map)) => map
            .get("value")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| match item {
                Value::String(text) => Some(text.clone()),
                Value::Object(map) => map.get("value").and_then(Value::as_str).map(str::to_string),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
    .chars()
    .take(MAX_TEXT_CHARS)
    .collect()
}

/// 暴露给 Agent 的工具定义。没有任何启用的服务器时不注入，避免浪费工具预算。
pub fn tool_definitions() -> Vec<Value> {
    let enabled = load_config()
        .map(|servers| servers.iter().any(|server| server.enabled))
        .unwrap_or(false);
    if !enabled {
        return Vec::new();
    }
    vec![
        json!({
            "type": "function",
            "function": {
                "name": "lsp_definition",
                "description": "用语言服务器精确查找「定义位置」：给文件路径与 0 起始的行/列，返回定义所在文件与行号。比 code_index 更准，能跨文件、解析类型与别名。重构前先定位定义。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "相对工作区的文件路径" },
                        "line": { "type": "integer", "description": "0 起始行号" },
                        "character": { "type": "integer", "description": "0 起始列号" }
                    },
                    "required": ["path", "line", "character"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "lsp_references",
                "description": "用语言服务器查找符号的全部真实引用（含类型、接口实现），比 find_references 的文本匹配可靠。改签名、重命名、删除符号前用它。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "相对工作区的文件路径" },
                        "line": { "type": "integer", "description": "0 起始行号" },
                        "character": { "type": "integer", "description": "0 起始列号" },
                        "include_declaration": { "type": "boolean", "description": "是否包含声明处，默认 true" }
                    },
                    "required": ["path", "line", "character"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "lsp_hover",
                "description": "读取某个标识符的语义信息：类型签名、文档注释、推导出的返回类型。写调用代码前先 hover，避免猜 API。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "相对工作区的文件路径" },
                        "line": { "type": "integer", "description": "0 起始行号" },
                        "character": { "type": "integer", "description": "0 起始列号" }
                    },
                    "required": ["path", "line", "character"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "lsp_document_symbols",
                "description": "列出单个文件里的所有符号（函数/类/字段/常量）与行号，用于快速掌握文件结构。",
                "parameters": {
                    "type": "object",
                    "properties": { "path": { "type": "string", "description": "相对工作区的文件路径" } },
                    "required": ["path"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "lsp_workspace_symbols",
                "description": "按名称在整个工作区搜索符号定义（语义级），适合只知道类名/函数名、不知道在哪个文件的情况。",
                "parameters": {
                    "type": "object",
                    "properties": { "query": { "type": "string", "description": "符号名或其片段" } },
                    "required": ["query"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "lsp_diagnostics",
                "description": "读取语言服务器实时诊断（编译错误、类型错误、未使用变量）。写完后先调用它定位问题，再决定是否跑完整构建。path 省略时返回全工作区最近一次诊断。",
                "parameters": {
                    "type": "object",
                    "properties": { "path": { "type": "string", "description": "可选：只看某个文件的诊断" } },
                    "required": []
                }
            }
        }),
    ]
}

async fn document_query(
    tool: &str,
    args: &Value,
    ws: &Workspace,
) -> AppResult<(Value, String)> {
    let rel = args.get("path").and_then(Value::as_str).unwrap_or("").trim();
    if rel.is_empty() {
        return Err(AppError::Config("请提供工作区内的文件路径".into()));
    }
    let abs = ws.resolve(rel)?;
    let language = infer_language(&abs);
    if language.is_empty() {
        return Err(AppError::Config(format!("无法识别文件类型：{rel}")));
    }
    let servers = load_config()?;
    let config = select_server(&servers, language).ok_or_else(|| {
        AppError::Config(format!(
            "没有为 {language} 配置启用的 LSP 服务器。请在设置 → 智能体 → LSP 语言服务器里启用，例如 rust-analyzer / pyright / gopls"
        ))
    })?;
    let key = ensure_client(config, &ws.root).await?;
    let uri = locked_sync_document(&key, ws, rel).await?;

    let method = match tool {
        "lsp_definition" => "textDocument/definition",
        "lsp_references" => "textDocument/references",
        "lsp_hover" => "textDocument/hover",
        "lsp_document_symbols" => "textDocument/documentSymbol",
        _ => return Err(AppError::Config(format!("未知的 LSP 工具：{tool}"))),
    };
    let params = match tool {
        "lsp_document_symbols" => json!({ "textDocument": { "uri": uri } }),
        "lsp_references" => {
            let mut value = position_args(args, &uri)?;
            value["context"] = json!({
                "includeDeclaration": args.get("include_declaration").and_then(Value::as_bool).unwrap_or(true)
            });
            value
        }
        _ => position_args(args, &uri)?,
    };
    let raw = locked_request(&key, method, params).await?;
    let (value, context) = match tool {
        "lsp_definition" | "lsp_references" => {
            let locations = locations_from_value(&raw);
            let text = if locations.is_empty() {
                "语言服务器没有返回任何位置。".to_string()
            } else {
                format!(
                    "{} 共 {} 处：\n{}",
                    if tool == "lsp_definition" { "定义位置" } else { "引用位置" },
                    locations.len(),
                    locations
                        .iter()
                        .map(|item| format!(
                            "{}:{}:{}",
                            item["path"].as_str().unwrap_or(""),
                            item["line"].as_u64().unwrap_or(0),
                            item["character"].as_u64().unwrap_or(0),
                        ))
                        .collect::<Vec<_>>()
                        .join("\n")
                )
            };
            (json!({ "locations": locations }), text)
        }
        "lsp_hover" => {
            let text = hover_text(&raw);
            (json!({ "content": text }), text)
        }
        "lsp_document_symbols" => {
            let mut symbols = Vec::new();
            symbols_from_value(&raw, "", &mut symbols);
            let text = symbols
                .iter()
                .map(|symbol| {
                    format!(
                        "{} {} · 第 {} 行",
                        symbol["name"].as_str().unwrap_or(""),
                        symbol["detail"].as_str().unwrap_or(""),
                        symbol["line"].as_u64().unwrap_or(0),
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            (json!({ "symbols": symbols }), text)
        }
        _ => unreachable!(),
    };
    Ok((value, context))
}

/// 在连接锁内同步文档；请求失败时丢弃这条可能半死的连接，下一次自动重建。
async fn locked_sync_document(key: &str, ws: &Workspace, rel: &str) -> AppResult<String> {
    let mut map = clients().lock().await;
    let result = match map.get_mut(key) {
        Some(client) => sync_document(client, ws, rel).await.map(|(uri, _)| uri),
        None => Err(AppError::Engine("LSP 连接已断开，请重试".into())),
    };
    if result.is_err() {
        drop(map);
        drop_client(key).await;
    }
    result
}

async fn locked_request(key: &str, method: &str, params: Value) -> AppResult<Value> {
    let mut map = clients().lock().await;
    let result = match map.get_mut(key) {
        Some(client) => client.request_raw(method, params).await,
        None => Err(AppError::Engine("LSP 连接已断开，请重试".into())),
    };
    if result.is_err() {
        drop(map);
        drop_client(key).await;
    }
    result
}

async fn locked_diagnostics_sync(key: &str, ws: &Workspace, rel: &str) -> AppResult<()> {
    let mut map = clients().lock().await;
    let result = match map.get_mut(key) {
        Some(client) => sync_document(client, ws, rel).await.map(|_| ()),
        None => Err(AppError::Engine("LSP 连接已断开，请重试".into())),
    };
    drop(map);
    if result.is_err() {
        drop_client(key).await;
        return result;
    }
    // 不占连接锁等待通知：同一工作区的其它查询不该被诊断工具卡住。
    tokio::time::sleep(Duration::from_millis(DIAG_WAIT_MS)).await;
    Ok(())
}

pub async fn call_tool(tool: &str, args: &Value, ws: &Workspace) -> AppResult<(Value, String)> {
    match tool {
        "lsp_diagnostics" => diagnostics_tool(args, ws).await,
        "lsp_workspace_symbols" => workspace_symbols_tool(args, ws).await,
        _ => document_query(tool, args, ws).await,
    }
}

async fn workspace_symbols_tool(args: &Value, ws: &Workspace) -> AppResult<(Value, String)> {
    let query = args.get("query").and_then(Value::as_str).unwrap_or("").trim();
    if query.is_empty() {
        return Err(AppError::Config("请提供要搜索的符号名".into()));
    }
    let servers = load_config()?;
    let config = servers
        .iter()
        .find(|server| server.enabled)
        .ok_or_else(|| AppError::Config("没有启用的 LSP 服务器".into()))?;
    let key = ensure_client(config, &ws.root).await?;
    let raw = locked_request(&key, "workspace/symbol", json!({ "query": query })).await?;
    let mut symbols = Vec::new();
    symbols_from_value(&raw, "", &mut symbols);
    let text = symbols
        .iter()
        .map(|symbol| {
            format!(
                "{} · 第 {} 行",
                symbol["name"].as_str().unwrap_or(""),
                symbol["line"].as_u64().unwrap_or(0),
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    Ok((json!({ "symbols": symbols }), text))
}

async fn diagnostics_tool(args: &Value, ws: &Workspace) -> AppResult<(Value, String)> {
    let rel = args
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty());
    if let Some(rel) = rel {
        let abs = ws.resolve(rel)?;
        let language = infer_language(&abs);
        let servers = load_config()?;
        let Some(config) = select_server(&servers, language) else {
            return Err(AppError::Config(format!(
                "没有为 {language} 配置启用的 LSP 服务器"
            )));
        };
        let key = ensure_client(config, &ws.root).await?;
        locked_diagnostics_sync(&key, ws, rel).await?;
        let uri = path_to_uri(&abs);
        let items = diagnostics().lock().await.get(&uri).cloned().unwrap_or_default();
        let text = summarize_diagnostics(&items);
        return Ok((json!({ "path": rel, "diagnostics": items }), text));
    }
    // 只返回当前工作区 URI 前缀下的诊断，避免跨项目串味。
    let prefix = path_to_uri(&ws.root);
    let all: Vec<Value> = diagnostics()
        .lock()
        .await
        .iter()
        .filter(|(uri, _)| uri.starts_with(&prefix))
        .flat_map(|(_, items)| items.iter().cloned())
        .take(MAX_DIAGNOSTICS)
        .collect();
    let text = summarize_diagnostics(&all);
    Ok((json!({ "diagnostics": all }), text))
}

fn summarize_diagnostics(items: &[Value]) -> String {
    if items.is_empty() {
        return "语言服务器没有报告诊断。注意：未打开的文件可能尚未被分析，必要时请用 run_command 跑完整检查。".to_string();
    }
    items
        .iter()
        .map(|item| {
            let uri = item.get("uri").and_then(Value::as_str).unwrap_or("");
            let line = item
                .pointer("/range/start/line")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                + 1;
            let severity = item.get("severity").and_then(Value::as_u64).unwrap_or(3);
            let message = item.get("message").and_then(Value::as_str).unwrap_or("");
            format!(
                "{}:{} [{}] {}",
                display_uri(uri),
                line,
                match severity {
                    1 => "error",
                    2 => "warning",
                    3 => "info",
                    _ => "hint",
                },
                message
            )
        })
        .take(80)
        .collect::<Vec<_>>()
        .join("\n")
}

/// 文件被写工具改动后，重置文档版本，下一次查询会用磁盘全文重新打开。
pub fn invalidate_workspace(root: &Path) {
    let key_prefix = format!("@{}", root.to_string_lossy());
    let rt = tokio::runtime::Handle::try_current();
    if let Ok(handle) = rt {
        handle.spawn(async move {
            let mut map = clients().lock().await;
            let keys: Vec<String> = map
                .keys()
                .filter(|key| key.ends_with(&key_prefix))
                .cloned()
                .collect();
            for key in keys {
                if let Some(client) = map.get_mut(&key) {
                    client.opened.clear();
                }
            }
        });
    }
}

/// 设置页展示：不启动服务器，只检查命令是否存在，避免打开设置就拉起一堆进程。
fn command_exists(command: &str) -> bool {
    let probe = if cfg!(windows) { "where" } else { "which" };
    std::process::Command::new(probe)
        .arg(command)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

pub async fn refresh_statuses() -> AppResult<Vec<LspServerStatus>> {
    let servers = load_config()?;
    let mut result = Vec::new();
    for server in servers {
        let ok = command_exists(&server.command);
        result.push(LspServerStatus {
            name: server.name.clone(),
            enabled: server.enabled,
            ok,
            languages: server.language_ids.clone(),
            error: if ok {
                String::new()
            } else {
                format!("找不到命令 {}，请先安装语言服务器或改用绝对路径", server.command)
            },
        });
    }
    *statuses().lock().await = result.clone();
    Ok(result)
}

pub fn cached_statuses() -> Vec<LspServerStatus> {
    statuses()
        .try_lock()
        .map(|guard| guard.clone())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_content_length_frame() {
        let body = br#"{"jsonrpc":"2.0","id":1,"result":{}}"#;
        let mut raw = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
        raw.extend_from_slice(body);
        raw.extend_from_slice(b"Content-Length: 9\r\n\r\nnext");
        let (total, start) = parse_frame(&raw).expect("应解析出完整帧");
        assert_eq!(&raw[start..total], body);
        assert_eq!(parse_frame(&raw[..total - 1]), None);
    }

    #[test]
    fn infers_languages() {
        assert_eq!(infer_language(Path::new("src/main.rs")), "rust");
        assert_eq!(infer_language(Path::new("a.tsx")), "typescriptreact");
        assert_eq!(infer_language(Path::new("a.unknown")), "");
    }

    #[test]
    fn maps_uri_roundtrip() {
        let path = PathBuf::from("/tmp/foru demo/文件.rs");
        let uri = path_to_uri(&path);
        assert!(uri.starts_with("file:///tmp/foru%20demo/"));
        assert_eq!(uri_to_path(&uri), Some(path));
    }

    #[test]
    fn validates_config() {
        let mut config = LspServerConfig {
            name: "bad name".into(),
            language_ids: vec!["rust".into()],
            command: "rust-analyzer".into(),
            args: vec![],
            enabled: true,
        };
        assert!(config.validate().is_err());
        config.name = "rust".into();
        assert!(config.validate().is_ok());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn speaks_content_length_json_rpc_over_stdio() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("foru_lsp_test_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("fake-lsp.py");
        std::fs::write(
            &script,
            r#"import json, sys
out = sys.stdout.buffer
def send(obj):
    body = json.dumps(obj).encode()
    out.write(("Content-Length: %d\r\n\r\n" % len(body)).encode() + body)
    out.flush()
while True:
    headers = {}
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            sys.exit(0)
        if line in (b"\r\n", b"\n"):
            break
        key, value = line.decode().split(":", 1)
        headers[key.strip().lower()] = int(value.strip())
    req = json.loads(sys.stdin.buffer.read(headers["content-length"]))
    if req.get("method") == "initialize":
        send({"jsonrpc":"2.0","id":req["id"],"result":{"capabilities":{}}})
    elif req.get("method") == "textDocument/definition":
        uri = req["params"]["textDocument"]["uri"]
        send({"jsonrpc":"2.0","id":req["id"],"result":[{"uri":uri,"range":{"start":{"line":9,"character":2},"end":{"line":9,"character":4}}}]})
    elif req.get("method") == "initialized":
        continue
    else:
        send({"jsonrpc":"2.0","id":req.get("id",0),"result":None})
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let config = LspServerConfig {
            name: "fake".into(),
            language_ids: vec!["rust".into()],
            command: "python3".into(),
            args: vec![script.to_string_lossy().to_string()],
            enabled: true,
        };
        let mut client = LspClient::spawn(&config, &dir).await.unwrap();
        let pending = client.pending.clone();
        let stdout = client._child.stdout.take().unwrap();
        tokio::spawn(reader_loop(stdout, pending));

        client.initialize(&dir).await.unwrap();
        let result = client
            .request_raw(
                "textDocument/definition",
                json!({
                    "textDocument": { "uri": "file:///tmp/a.rs" },
                    "position": { "line": 0, "character": 0 }
                }),
            )
            .await
            .unwrap();
        let locations = locations_from_value(&result);
        assert_eq!(locations.len(), 1);
        assert_eq!(locations[0]["line"], 10);
        assert_eq!(locations[0]["character"], 3);

        drop(client);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
