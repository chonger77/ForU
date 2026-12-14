//! 结构化诊断：把各工具链的输出解析成统一的「文件:行:列 + 级别 + 代码 + 消息」。
//!
//! 三个消费方共用这一层：
//! - 提交前检查：失败时用结构化条目替换原始日志，用户可逐条定位；
//! - Agent 闭环：写操作后自动检查，把新增/未修复的错误注入下一轮；
//! - 前端诊断面板：分组、筛选、点击定位、一键让模型修复。
//!
//! 解析器只做「文本 → 结构」的转换，不执行命令，因此可以单独测试。

use std::collections::HashSet;
use std::path::Path;
use std::sync::OnceLock;

use regex::Regex;
use serde::Serialize;
use serde_json::Value;

/// 单次报告最多保留多少条诊断：超出后截断，避免一次构建失败刷爆前端与上下文。
const MAX_DIAGNOSTICS: usize = 200;
/// 单条消息的最大字符数：编译器偶尔会把整段类型签名塞进 message。
const MAX_MESSAGE_CHARS: usize = 400;
/// 原始输出摘要上限（回灌模型与前端兜底展示共用）。
const MAX_RAW_EXCERPT: usize = 4000;
/// 注入模型的诊断行数上限。
const MAX_INJECT_LINES: usize = 25;

/// 一条结构化诊断。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Diagnostic {
    /// 工作区相对路径（绝对路径会被裁成相对路径）。
    pub file: String,
    /// 1-based 行号；0 表示工具没给出行号。
    pub line: u32,
    /// 1-based 列号；0 表示工具没给出列号。
    pub column: u32,
    /// error / warning / info。
    pub severity: String,
    /// 规则号或错误码，例如 E0308 / TS2322 / no-unused-vars。
    pub code: String,
    /// 诊断消息（已压缩成单行并截断）。
    pub message: String,
    /// 来源解析器：rustc / tsc / eslint / generic。
    pub source: String,
}

/// 按级别统计的数量。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticCounts {
    pub error: u32,
    pub warning: u32,
    pub info: u32,
}

/// 一次诊断运行的完整报告。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticReport {
    pub command: String,
    /// 人类可读的检查名，例如「cargo check」。
    pub label: String,
    /// 命令是否成功退出（注意：命令成功但可能有 warning）。
    pub ok: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub duration_ms: u64,
    /// 实际命中的解析器，逗号分隔；none = 没有解析出结构化条目。
    pub parser: String,
    pub diagnostics: Vec<Diagnostic>,
    pub counts: DiagnosticCounts,
    /// 去重后的总条数（可能大于 diagnostics.len()，超出部分被截断）。
    pub total: u32,
    pub truncated: bool,
    /// 与上一次诊断相比新增的条数。
    pub new_count: u32,
    /// 与上一次诊断相比已消失（已修复）的条数。
    pub fixed_count: u32,
    /// 失败时的高信号原始输出摘要（结构化解析失败时的兜底）。
    pub raw_excerpt: String,
}

/// 自动检测出的诊断命令。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticCommand {
    pub command: String,
    pub label: String,
}

/// 构造一份空报告（例如触顶停止复验时只用来承载提示）。
pub fn empty_report(command: &str, label: &str) -> DiagnosticReport {
    DiagnosticReport {
        command: command.to_string(),
        label: label.to_string(),
        ok: false,
        exit_code: None,
        timed_out: false,
        duration_ms: 0,
        parser: "none".to_string(),
        diagnostics: Vec::new(),
        counts: DiagnosticCounts::default(),
        total: 0,
        truncated: false,
        new_count: 0,
        fixed_count: 0,
        raw_excerpt: String::new(),
    }
}

fn severity_rank(severity: &str) -> u8 {
    match severity {
        "error" => 0,
        "warning" => 1,
        _ => 2,
    }
}

fn clip_message(text: &str) -> String {
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = one_line.chars().take(MAX_MESSAGE_CHARS).collect();
    if one_line.chars().count() > MAX_MESSAGE_CHARS {
        out.push('…');
    }
    out
}

/// 把工具给出的路径统一成工作区相对路径。
fn normalize_path(root: &Path, raw: &str) -> String {
    let raw = raw.trim().trim_matches('"').trim_matches('\'');
    let raw = raw.strip_prefix("file://").unwrap_or(raw);
    let path = Path::new(raw);
    let rel = if path.is_absolute() {
        path.strip_prefix(root)
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|_| path.to_path_buf())
    } else {
        path.to_path_buf()
    };
    let mut text = rel.to_string_lossy().replace('\\', "/");
    while let Some(rest) = text.strip_prefix("./") {
        text = rest.to_string();
    }
    if text == "." {
        text.clear();
    }
    text
}

/// 去重（同文件同行同列同消息只留一条）并按「级别 → 文件 → 行 → 列」排序。
fn dedupe_sort(items: Vec<Diagnostic>) -> Vec<Diagnostic> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut kept: Vec<Diagnostic> = Vec::with_capacity(items.len());
    for item in items {
        let key = format!(
            "{}:{}:{}:{}",
            item.file,
            item.line,
            item.column,
            item.message.chars().take(80).collect::<String>()
        );
        if seen.insert(key) {
            kept.push(item);
        }
    }
    kept.sort_by(|a, b| {
        severity_rank(&a.severity)
            .cmp(&severity_rank(&b.severity))
            .then_with(|| a.file.cmp(&b.file))
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.column.cmp(&b.column))
    });
    kept
}

fn tsc_paren_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?m)^\s*(?P<file>[^\s:][^(]*?)\((?P<line>\d+),(?P<col>\d+)\)\s*:\s*(?P<sev>error|warning)\s*(?P<code>TS\d+)?\s*:?\s*(?P<msg>.*)$",
        )
        .unwrap()
    })
}

fn tsc_dash_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?m)^\s*(?P<file>.+?):(?P<line>\d+):(?P<col>\d+)\s*(?:-\s*)?(?P<sev>error|warning)\s+(?P<code>TS\d+)\s*:?\s*(?P<msg>.*)$",
        )
        .unwrap()
    })
}

fn generic_inline_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?m)^\s*(?P<file>[^\s:][^:\n]*?):(?P<line>\d+)(?::(?P<col>\d+))?:\s*(?P<sev>error|warning|fatal|错误|警告)[:：]?\s*(?P<msg>.*)$",
        )
        .unwrap()
    })
}

fn generic_level_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?m)^\s*(?P<sev>error|warning)(?:\[(?P<code>[^\]]+)\])?\s*[:：]\s*(?P<msg>.*)$",
        )
        .unwrap()
    })
}

fn arrow_location_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^(?P<file>[^\s:][^:]*):(?P<line>\d+):(?P<col>\d+)\s*$").unwrap()
    })
}

fn normalize_severity(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "error" | "fatal" | "错误" => "error".to_string(),
        "warning" | "警告" => "warning".to_string(),
        _ => "info".to_string(),
    }
}

/// 解析 `cargo --message-format=json` 的输出：只取 compiler-message，
/// 每条取 primary span；宏展开等没有真实文件位置的条目直接跳过。
pub fn parse_rustc_json(root: &Path, text: &str) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if !line.starts_with('{') {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if value.get("reason").and_then(|v| v.as_str()) != Some("compiler-message") {
            continue;
        }
        let Some(message) = value.get("message") else {
            continue;
        };
        let level = message.get("level").and_then(|v| v.as_str()).unwrap_or("");
        let severity = match level {
            "error" | "warning" => level.to_string(),
            "failure-note" | "note" | "help" => "info".to_string(),
            _ => continue,
        };
        let text_msg = message
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if text_msg.is_empty() {
            continue;
        }
        let code = message
            .get("code")
            .and_then(|c| c.get("code"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let span = message
            .get("spans")
            .and_then(|v| v.as_array())
            .and_then(|list| {
                list.iter()
                    .find(|span| {
                        span.get("is_primary")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false)
                    })
                    .or_else(|| list.first())
            });
        let Some(span) = span else {
            continue;
        };
        let file = span
            .get("file_name")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        // <macro> / <anon> 这类虚拟文件无法定位，跳过。
        if file.is_empty() || file.starts_with('<') {
            continue;
        }
        out.push(Diagnostic {
            file: normalize_path(root, file),
            line: span.get("line_start").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
            column: span.get("column_start").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
            severity,
            code,
            message: clip_message(text_msg),
            source: "rustc".to_string(),
        });
    }
    out
}

/// 解析 tsc：同时支持 `file(line,col): error TSxxxx: msg`（--pretty false）
/// 与 `file:line:col - error TSxxxx: msg`（--pretty true）两种排版。
pub fn parse_tsc(root: &Path, text: &str) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    for regex in [tsc_paren_re(), tsc_dash_re()] {
        for caps in regex.captures_iter(text) {
            let Some(file) = caps.name("file").map(|m| m.as_str().trim()) else {
                continue;
            };
            if file.is_empty() || file.starts_with('<') {
                continue;
            }
            let message = caps.name("msg").map(|m| m.as_str()).unwrap_or("");
            if message.trim().is_empty() {
                continue;
            }
            out.push(Diagnostic {
                file: normalize_path(root, file),
                line: caps
                    .name("line")
                    .and_then(|m| m.as_str().parse().ok())
                    .unwrap_or(0),
                column: caps
                    .name("col")
                    .and_then(|m| m.as_str().parse().ok())
                    .unwrap_or(0),
                severity: normalize_severity(
                    caps.name("sev").map(|m| m.as_str()).unwrap_or("error"),
                ),
                code: caps
                    .name("code")
                    .map(|m| m.as_str().to_string())
                    .unwrap_or_default(),
                message: clip_message(message),
                source: "tsc".to_string(),
            });
        }
    }
    out
}

/// 解析 eslint 的 JSON 输出（`eslint -f json`）：数组或 `{results:[...]}` 都支持。
pub fn parse_eslint_json(root: &Path, text: &str) -> Vec<Diagnostic> {
    let trimmed = text.trim();
    let json = if trimmed.starts_with('[') || trimmed.starts_with('{') {
        trimmed
    } else {
        // 前面可能混着进度日志：取第一个 JSON 数组。
        let Some(start) = text.find('[') else {
            return Vec::new();
        };
        let Some(end) = text.rfind(']') else {
            return Vec::new();
        };
        if end <= start {
            return Vec::new();
        }
        &text[start..=end]
    };
    let Ok(value) = serde_json::from_str::<Value>(json) else {
        return Vec::new();
    };
    let files = match value {
        Value::Array(items) => items,
        Value::Object(map) => match map.get("results").cloned() {
            Some(Value::Array(items)) => items,
            _ => return Vec::new(),
        },
        _ => return Vec::new(),
    };
    let mut out = Vec::new();
    for file in files {
        let file_path = file
            .get("filePath")
            .or_else(|| file.get("file"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if file_path.is_empty() {
            continue;
        }
        let Some(messages) = file.get("messages").and_then(|v| v.as_array()) else {
            continue;
        };
        for message in messages {
            let text_msg = message
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if text_msg.is_empty() {
                continue;
            }
            let severity = match message.get("severity").and_then(|v| v.as_u64()) {
                Some(2) => "error",
                Some(1) => "warning",
                _ => "info",
            };
            out.push(Diagnostic {
                file: normalize_path(root, file_path),
                line: message.get("line").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
                column: message.get("column").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
                severity: severity.to_string(),
                code: message
                    .get("ruleId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                message: clip_message(text_msg),
                source: "eslint".to_string(),
            });
        }
    }
    out
}

/// 通用解析：兼容 `file:line:col: error: msg` 以及 rustc/clippy 的
/// 「error[E0308]: msg → 下一行 --> file:line:col」两行式输出。
pub fn parse_generic(root: &Path, text: &str) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let mut pending: Option<(String, String, String)> = None;
    for raw in text.lines() {
        let line = raw.trim_end();
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("--> ") {
            if let Some((severity, code, message)) = pending.take() {
                if let Some(caps) = arrow_location_re().captures(rest.trim()) {
                    if let (Some(file), Some(line_no)) = (caps.name("file"), caps.name("line")) {
                        if !file.as_str().starts_with('<') {
                            out.push(Diagnostic {
                                file: normalize_path(root, file.as_str()),
                                line: line_no.as_str().parse().unwrap_or(0),
                                column: caps
                                    .name("col")
                                    .and_then(|m| m.as_str().parse().ok())
                                    .unwrap_or(0),
                                severity,
                                code,
                                message,
                                source: "generic".to_string(),
                            });
                        }
                    }
                }
            }
            continue;
        }
        if let Some(caps) = generic_inline_re().captures(line) {
            let message = caps.name("msg").map(|m| m.as_str()).unwrap_or("");
            if !message.trim().is_empty() {
                out.push(Diagnostic {
                    file: normalize_path(
                        root,
                        caps.name("file").map(|m| m.as_str()).unwrap_or(""),
                    ),
                    line: caps
                        .name("line")
                        .and_then(|m| m.as_str().parse().ok())
                        .unwrap_or(0),
                    column: caps
                        .name("col")
                        .and_then(|m| m.as_str().parse().ok())
                        .unwrap_or(0),
                    severity: normalize_severity(
                        caps.name("sev").map(|m| m.as_str()).unwrap_or("error"),
                    ),
                    code: String::new(),
                    message: clip_message(message),
                    source: "generic".to_string(),
                });
            }
            pending = None;
            continue;
        }
        if let Some(caps) = generic_level_re().captures(trimmed) {
            pending = Some((
                normalize_severity(caps.name("sev").map(|m| m.as_str()).unwrap_or("error")),
                caps.name("code")
                    .map(|m| m.as_str().to_string())
                    .unwrap_or_default(),
                clip_message(caps.name("msg").map(|m| m.as_str()).unwrap_or("")),
            ));
        } else {
            // 只认「错误行 + 紧邻的 --> 行」，中间隔了别的内容就丢弃。
            pending = None;
        }
    }
    out
}

/// 依次尝试各解析器并去重排序，返回（诊断列表, 命中的解析器标签）。
pub fn parse_output(root: &Path, stdout: &str, stderr: &str) -> (Vec<Diagnostic>, String) {
    let mut collected: Vec<Diagnostic> = Vec::new();
    let mut sources: Vec<&str> = Vec::new();

    let rustc = parse_rustc_json(root, stdout);
    if !rustc.is_empty() {
        sources.push("rustc-json");
        collected.extend(rustc);
    }
    let tsc = parse_tsc(root, stdout);
    if !tsc.is_empty() {
        sources.push("tsc");
        collected.extend(tsc);
    }
    let eslint = parse_eslint_json(root, stdout);
    if !eslint.is_empty() {
        sources.push("eslint");
        collected.extend(eslint);
    }
    // 通用解析吃 stderr 优先：tsc/cargo 的人读输出通常在这里，stdout 往往是 JSON。
    let combined = if stderr.trim().is_empty() {
        stdout.to_string()
    } else if stdout.trim().is_empty() {
        stderr.to_string()
    } else {
        format!("{stderr}\n{stdout}")
    };
    let generic = parse_generic(root, &combined);
    if !generic.is_empty() {
        sources.push("generic");
        collected.extend(generic);
    }
    // stdout 没有结构化输出时，再试 stderr（少部分工具把 JSON 写到 stderr）。
    if collected.is_empty() {
        let rustc_err = parse_rustc_json(root, stderr);
        if !rustc_err.is_empty() {
            sources.push("rustc-json");
            collected.extend(rustc_err);
        }
        let tsc_err = parse_tsc(root, stderr);
        if !tsc_err.is_empty() {
            sources.push("tsc");
            collected.extend(tsc_err);
        }
        let eslint_err = parse_eslint_json(root, stderr);
        if !eslint_err.is_empty() {
            sources.push("eslint");
            collected.extend(eslint_err);
        }
    }

    let diagnostics = dedupe_sort(collected);
    let parser = if sources.is_empty() {
        "none".to_string()
    } else {
        sources.join(",")
    };
    (diagnostics, parser)
}

pub fn counts(diagnostics: &[Diagnostic]) -> DiagnosticCounts {
    let mut result = DiagnosticCounts::default();
    for item in diagnostics {
        match item.severity.as_str() {
            "error" => result.error += 1,
            "warning" => result.warning += 1,
            _ => result.info += 1,
        }
    }
    result
}

/// 诊断条目的稳定指纹：用于「与上次相比新增/已修复」的对比。
pub fn diagnostic_key(item: &Diagnostic) -> String {
    format!(
        "{}:{}:{}:{}",
        item.file,
        item.line,
        item.column,
        item.message.chars().take(80).collect::<String>()
    )
}

pub fn keys(diagnostics: &[Diagnostic]) -> HashSet<String> {
    diagnostics.iter().map(diagnostic_key).collect()
}

/// 把 run_shell 的 JSON 结果转成结构化报告。
pub fn report_from_output(
    root: &Path,
    command: &str,
    label: &str,
    run: &Value,
) -> DiagnosticReport {
    let stdout = run.get("stdout").and_then(|v| v.as_str()).unwrap_or("");
    let stderr = run.get("stderr").and_then(|v| v.as_str()).unwrap_or("");
    let exit_code = run
        .get("exitCode")
        .and_then(|v| v.as_i64())
        .map(|v| v as i32);
    let timed_out = run
        .get("timedOut")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let duration_ms = run.get("durationMs").and_then(|v| v.as_u64()).unwrap_or(0);
    let ok = !timed_out && exit_code == Some(0);
    let (mut diagnostics, parser) = parse_output(root, stdout, stderr);
    let counts = counts(&diagnostics);
    let total = diagnostics.len() as u32;
    let truncated = diagnostics.len() > MAX_DIAGNOSTICS;
    diagnostics.truncate(MAX_DIAGNOSTICS);
    let raw_excerpt = if ok {
        String::new()
    } else {
        crate::infra::workspace::summarize_failure(stdout, stderr, MAX_RAW_EXCERPT)
    };
    DiagnosticReport {
        command: command.to_string(),
        label: label.to_string(),
        ok,
        exit_code,
        timed_out,
        duration_ms,
        parser,
        diagnostics,
        counts,
        total,
        truncated,
        new_count: 0,
        fixed_count: 0,
        raw_excerpt,
    }
}

/// 人类可读的检查名：命令太长时在界面上不好看，这里统一成短标签。
pub fn command_label(command: &str) -> String {
    let lower = command.to_ascii_lowercase();
    if lower.contains("clippy") {
        "cargo clippy".to_string()
    } else if lower.contains("cargo") {
        "cargo check".to_string()
    } else if lower.contains("tsc") || lower.contains("typecheck") {
        "tsc --noEmit".to_string()
    } else if lower.contains("eslint") {
        "eslint".to_string()
    } else if lower.contains("go vet") {
        "go vet".to_string()
    } else {
        command
            .lines()
            .next()
            .unwrap_or(command)
            .trim()
            .chars()
            .take(48)
            .collect()
    }
}

/// 按项目类型挑一条诊断命令：返回 None 表示无法自动判断，需要用户手填。
pub fn detect_command(root: &Path) -> Option<DiagnosticCommand> {
    if root.join("Cargo.toml").is_file() {
        return Some(DiagnosticCommand {
            command: "cargo check --message-format=json".to_string(),
            label: "cargo check".to_string(),
        });
    }
    if root.join("tsconfig.json").is_file() {
        let command = if root.join("pnpm-lock.yaml").is_file() {
            "pnpm exec tsc --noEmit --pretty false"
        } else if root.join("yarn.lock").is_file() {
            "yarn tsc --noEmit --pretty false"
        } else if root.join("bun.lockb").is_file() {
            "bunx tsc --noEmit --pretty false"
        } else {
            "npx --yes tsc --noEmit --pretty false"
        };
        return Some(DiagnosticCommand {
            command: command.to_string(),
            label: "tsc --noEmit".to_string(),
        });
    }
    if root.join("go.mod").is_file() {
        return Some(DiagnosticCommand {
            command: "go vet ./...".to_string(),
            label: "go vet".to_string(),
        });
    }
    None
}

/// 生成注入下一轮对话的诊断块。
///
/// previous = 上一次同一命令的诊断指纹集合；用于告诉模型「哪些是这次改出来的新错误」，
/// 避免它反复去修早已修好的问题。
pub fn diagnostics_block(report: &DiagnosticReport, previous: &HashSet<String>) -> Option<String> {
    let current = keys(&report.diagnostics);
    let added = current.difference(previous).count();
    let still_open = current.intersection(previous).count();
    let fixed = previous.difference(&current).count();
    let mut lines = vec![format!("## 自动诊断（{}）", report.label)];
    if report.timed_out {
        lines.push(format!(
            "检查命令 {} 秒内未结束，已终止；下面的结果可能不完整。",
            report.duration_ms / 1000
        ));
    }
    if report.counts.error == 0 && report.counts.warning == 0 && report.diagnostics.is_empty() {
        lines.push("没有错误或警告。".to_string());
        return Some(lines.join("\n"));
    }
    lines.push(format!(
        "当前：{} 个错误、{} 个警告、{} 条提示；与上次相比：新增 {} 条、仍未修复 {} 条、已修复 {} 条。",
        report.counts.error, report.counts.warning, report.counts.info, added, still_open, fixed
    ));
    let mut sorted: Vec<&Diagnostic> = report.diagnostics.iter().collect();
    sorted.sort_by_key(|item| severity_rank(&item.severity));
    for item in sorted.iter().take(MAX_INJECT_LINES) {
        let code = if item.code.is_empty() {
            String::new()
        } else {
            format!("[{}] ", item.code)
        };
        lines.push(format!(
            "- {}:{}:{} {}{}: {}",
            item.file, item.line, item.column, code, item.severity, item.message
        ));
    }
    if report.diagnostics.len() > MAX_INJECT_LINES {
        lines.push(format!(
            "…还有 {} 条未列出（可在诊断面板查看全部）。",
            report.diagnostics.len() - MAX_INJECT_LINES
        ));
    }
    lines.push(
        "修复要求：按上面的 `文件:行:列` 定位，只改相关代码；修完继续下一轮，不要只声称修好。"
            .to_string(),
    );
    Some(lines.join("\n"))
}

/// 一行摘要：落库与审批提示用。
pub fn summary_line(report: &DiagnosticReport) -> String {
    let mut text = format!(
        "{} 个错误、{} 个警告",
        report.counts.error, report.counts.warning
    );
    if let Some(first) = report.diagnostics.iter().find(|item| item.severity == "error") {
        text.push_str(&format!(
            "；首个：{}:{}:{} {}",
            first.file, first.line, first.column, first.message
        ));
    } else if report.timed_out {
        text.push_str("；命令超时");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn root() -> PathBuf {
        PathBuf::from("/tmp/ws")
    }

    #[test]
    fn parses_rustc_json_messages() {
        let output = r#"{"reason":"compiler-message","message":{"level":"error","message":"mismatched types","code":{"code":"E0308"},"spans":[{"file_name":"src/main.rs","line_start":12,"column_start":5,"is_primary":true}]}}
{"reason":"compiler-artifact","message":null}
{"reason":"compiler-message","message":{"level":"warning","message":"unused variable: `x`","code":{"code":"unused_variables"},"spans":[{"file_name":"src/lib.rs","line_start":3,"column_start":9,"is_primary":true}]}}"#;
        let items = parse_rustc_json(&root(), output);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].file, "src/main.rs");
        assert_eq!(items[0].line, 12);
        assert_eq!(items[0].column, 5);
        assert_eq!(items[0].code, "E0308");
        assert_eq!(items[0].severity, "error");
        assert_eq!(items[1].severity, "warning");
    }

    #[test]
    fn parses_tsc_both_layouts() {
        let pretty = "src/app.ts(12,5): error TS2322: Type 'string' is not assignable to type 'number'.\nsrc/util.ts(3,1): warning TS6133: 'x' is declared but its value is never read.";
        let items = parse_tsc(&root(), pretty);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].code, "TS2322");
        assert_eq!(items[0].column, 5);
        assert_eq!(items[1].severity, "warning");

        let dash = "src/app.ts:12:5 - error TS2322: Type 'string' is not assignable to type 'number'.";
        let items = parse_tsc(&root(), dash);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].file, "src/app.ts");
        assert_eq!(items[0].line, 12);
    }

    #[test]
    fn parses_eslint_json_reports() {
        let output = r#"[{"filePath":"/tmp/ws/src/a.tsx","messages":[{"line":4,"column":7,"severity":2,"ruleId":"no-unused-vars","message":"'foo' is assigned a value but never used."},{"line":9,"column":1,"severity":1,"ruleId":"eqeqeq","message":"Expected '===' and instead saw '=='."}]}]"#;
        let items = parse_eslint_json(&root(), output);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].file, "src/a.tsx");
        assert_eq!(items[0].code, "no-unused-vars");
        assert_eq!(items[0].severity, "error");
        assert_eq!(items[1].severity, "warning");
    }

    #[test]
    fn parses_generic_arrow_and_inline_forms() {
        let text = "error[E0308]: mismatched types\n --> src/main.rs:12:5\n  |\nsrc/other.rs:7:3: error: cannot find value `foo`\n";
        let items = parse_generic(&root(), text);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].file, "src/main.rs");
        assert_eq!(items[0].line, 12);
        assert_eq!(items[0].code, "E0308");
        assert_eq!(items[1].file, "src/other.rs");
        assert_eq!(items[1].line, 7);
    }

    #[test]
    fn dedupes_and_sorts_errors_first() {
        let items = vec![
            Diagnostic {
                file: "b.ts".into(),
                line: 2,
                column: 1,
                severity: "warning".into(),
                code: String::new(),
                message: "warn".into(),
                source: "generic".into(),
            },
            Diagnostic {
                file: "a.ts".into(),
                line: 5,
                column: 2,
                severity: "error".into(),
                code: "TS1".into(),
                message: "boom".into(),
                source: "tsc".into(),
            },
            Diagnostic {
                file: "a.ts".into(),
                line: 5,
                column: 2,
                severity: "error".into(),
                code: "TS1".into(),
                message: "boom".into(),
                source: "generic".into(),
            },
        ];
        let sorted = dedupe_sort(items);
        assert_eq!(sorted.len(), 2);
        assert_eq!(sorted[0].severity, "error");
        assert_eq!(sorted[0].file, "a.ts");
    }

    #[test]
    fn report_extracts_counts_and_ok_state() {
        let run = serde_json::json!({
            "exitCode": 1,
            "timedOut": false,
            "durationMs": 120,
            "stdout": "src/app.ts(3,1): error TS1005: ';' expected.",
            "stderr": ""
        });
        let report = report_from_output(&root(), "tsc --noEmit", "tsc", &run);
        assert!(!report.ok);
        assert_eq!(report.counts.error, 1);
        assert_eq!(report.parser, "tsc");
        assert_eq!(report.diagnostics[0].line, 3);
    }

    #[test]
    fn block_reports_new_and_fixed_counts() {
        let diagnostic = Diagnostic {
            file: "src/a.rs".into(),
            line: 3,
            column: 1,
            severity: "error".into(),
            code: "E1".into(),
            message: "boom".into(),
            source: "rustc".into(),
        };
        let mut report = empty_report("cargo check", "cargo check");
        report.diagnostics = vec![diagnostic];
        report.counts = counts(&report.diagnostics);
        let mut previous = HashSet::new();
        previous.insert("src/old.rs:1:1:gone".to_string());
        let block = diagnostics_block(&report, &previous).unwrap();
        assert!(block.contains("新增 1 条"));
        assert!(block.contains("已修复 1 条"));
        assert!(block.contains("src/a.rs:3:1"));
    }

    #[test]
    fn detects_project_command_by_marker_file() {
        let dir = std::env::temp_dir().join(format!(
            "foru_diag_detect_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Cargo.toml"), "[package]\nname='x'\n").unwrap();
        let found = detect_command(&dir).unwrap();
        assert!(found.command.contains("cargo check"));
        std::fs::write(dir.join("tsconfig.json"), "{}").unwrap();
        // Cargo 优先：Rust 项目的诊断更快、结构化程度更高。
        assert!(detect_command(&dir).unwrap().command.contains("cargo check"));
        std::fs::remove_file(dir.join("Cargo.toml")).unwrap();
        let ts = detect_command(&dir).unwrap();
        assert!(ts.command.contains("tsc"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
