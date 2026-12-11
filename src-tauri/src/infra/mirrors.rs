//! 网络与换源中心：国内镜像目录、生效计划、Shell/Git/Homebrew 写入与回滚。
//!
//! 设计原则：
//! 1. 所有写操作都先生成可读的「计划」，用户确认后才落盘；
//! 2. 只操作带 ForU 标记的托管区块，不重写用户的原始配置；
//! 3. 每次应用前备份到应用数据目录，保留可回滚快照；
//! 4. 只接受 http/https 镜像地址，环境变量名与值都做严格校验。

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::error::{AppError, AppResult};

pub const CONFIG_KEY: &str = "mirror.config";
pub const HISTORY_KEY: &str = "mirror.history";
const BEGIN: &str = "# >>> FORU MIRRORS BEGIN >>>";
const END: &str = "# <<< FORU MIRRORS END <<<";
const HISTORY_LIMIT: usize = 20;

pub const CATEGORY_IDS: [&str; 7] = [
    "homebrew", "github", "python", "node", "rust", "go", "huggingface",
];

/// 每个类别管理的全部环境变量。官方源也要显式 unset，避免旧的 export 残留。
const CATEGORY_ENV_KEYS: [(&str, &[&str]); 7] = [
    ("homebrew", &["HOMEBREW_BREW_GIT_REMOTE", "HOMEBREW_CORE_GIT_REMOTE", "HOMEBREW_API_DOMAIN", "HOMEBREW_BOTTLE_DOMAIN"]),
    ("github", &["GIT_GITHUB_PROXY"]),
    ("python", &["PIP_INDEX_URL", "UV_DEFAULT_INDEX"]),
    ("node", &["NPM_CONFIG_REGISTRY"]),
    ("rust", &["RUSTUP_DIST_SERVER", "RUSTUP_UPDATE_ROOT"]),
    ("go", &["GOPROXY", "GOSUMDB"]),
    ("huggingface", &["HF_ENDPOINT"]),
];

/// 用户选择：每个类别一个源 id，`custom` 时读 `custom[category]`。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorConfig {
    pub homebrew: String,
    pub github: String,
    pub python: String,
    pub node: String,
    pub rust: String,
    pub go: String,
    pub huggingface: String,
    #[serde(default)]
    pub custom: HashMap<String, String>,
    /// 留空表示自动探测当前登录 Shell。
    #[serde(default)]
    pub shell_path: String,
    #[serde(default = "yes")]
    pub manage_shell: bool,
    #[serde(default = "yes")]
    pub manage_git: bool,
    #[serde(default = "yes")]
    pub manage_brew_remote: bool,
    /// 同步到「运行时中心」的模型下载/引擎安装镜像。
    #[serde(default = "yes")]
    pub sync_runtime: bool,
    #[serde(default = "yes")]
    pub no_auto_update: bool,
    #[serde(default = "yes")]
    pub no_env_hints: bool,
    /// 把 git@github.com: 也改写成 HTTPS 代理地址。
    #[serde(default)]
    pub git_ssh_rewrite: bool,
    /// 应用内 Markdown / 文档里的 GitHub 链接是否自动走当前网关。
    #[serde(default = "yes")]
    pub auto_accelerate_links: bool,
}

fn yes() -> bool { true }

impl Default for MirrorConfig {
    fn default() -> Self {
        Self {
            homebrew: "ustc".into(),
            github: "gh-proxy-com".into(),
            python: "tsinghua".into(),
            node: "npmmirror".into(),
            rust: "rsproxy".into(),
            go: "goproxy-cn".into(),
            huggingface: "hf-mirror".into(),
            custom: HashMap::new(),
            shell_path: String::new(),
            manage_shell: true,
            manage_git: true,
            manage_brew_remote: true,
            sync_runtime: true,
            no_auto_update: true,
            no_env_hints: true,
            git_ssh_rewrite: false,
            auto_accelerate_links: true,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorPreset {
    pub id: String,
    pub category: String,
    pub label: String,
    pub note: String,
    pub home: String,
    pub probe: String,
    /// 环境变量键值；空值表示需要显式 unset。
    pub values: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorCategoryInfo {
    pub id: String,
    pub label: String,
    pub desc: String,
    pub recommended: String,
    pub official: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorLink {
    pub label: String,
    pub desc: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorCatalog {
    pub categories: Vec<MirrorCategoryInfo>,
    pub presets: Vec<MirrorPreset>,
    pub links: Vec<MirrorLink>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorPlan {
    pub shell_path: String,
    pub shell_name: String,
    pub env_lines: Vec<(String, String)>,
    pub removals: Vec<String>,
    pub shell_snippet: String,
    pub git_snippet: String,
    pub git_file_snippet: String,
    pub brew_commands: Vec<String>,
    pub conflicts: Vec<String>,
    pub preview: String,
    pub needs_restart_shell: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorAction {
    pub step: String,
    pub status: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorApplyResult {
    pub actions: Vec<MirrorAction>,
    pub backup_dir: String,
    pub history_id: String,
    pub config: MirrorConfig,
}

#[derive(Debug, Clone)]
pub struct MirrorApplyFiles {
    pub actions: Vec<MirrorAction>,
    pub backup_dir: PathBuf,
    pub shell_path: String,
    pub shell_name: String,
    pub env_count: usize,
    pub previous_brew_remotes: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorHistoryEntry {
    pub id: String,
    pub applied_at: String,
    pub config: MirrorConfig,
    pub backup_dir: String,
    /// 应用时实际写入的 Shell 路径；回滚必须用它，而不是用户当前草稿。
    #[serde(default)]
    pub shell_path: String,
    pub brew_remotes: BTreeMap<String, String>,
    pub summary: String,
    #[serde(default)]
    pub restored_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorStatus {
    pub shell_path: String,
    pub shell_exists: bool,
    pub managed_block: bool,
    pub git_managed: bool,
    pub brew_installed: bool,
    pub brew_prefix: String,
    pub brew_remotes: BTreeMap<String, String>,
    pub effective_env: BTreeMap<String, String>,
    pub config: MirrorConfig,
    pub applied_at: String,
    pub backup_count: usize,
    pub restored_at: String,
}

#[derive(Debug, Clone)]
pub struct MirrorStatusSnapshot {
    pub config: MirrorConfig,
    pub applied_at: String,
    pub restored_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorProbeResult {
    pub url: String,
    pub ok: bool,
    pub latency_ms: u64,
    pub status: u16,
    pub error: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorCacheInfo {
    pub path: String,
    pub exists: bool,
    pub bytes: u64,
    pub file_count: usize,
    pub note: String,
}

fn p(
    category: &str,
    id: &str,
    label: &str,
    note: &str,
    home: &str,
    probe: &str,
    values: &[(&str, &str)],
) -> MirrorPreset {
    MirrorPreset {
        id: id.into(),
        category: category.into(),
        label: label.into(),
        note: note.into(),
        home: home.into(),
        probe: probe.into(),
        values: values.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
    }
}

fn link(label: &str, desc: &str, url: &str) -> MirrorLink {
    MirrorLink { label: label.into(), desc: desc.into(), url: url.into() }
}

fn catalog_data() -> &'static MirrorCatalog {
    static DATA: OnceLock<MirrorCatalog> = OnceLock::new();
    DATA.get_or_init(|| MirrorCatalog {
        categories: vec![
            MirrorCategoryInfo { id: "homebrew".into(), label: "Homebrew".into(), desc: "仓库、API 与瓶装包下载源；同时可清理卡死的缓存。".into(), recommended: "ustc".into(), official: "official".into() },
            MirrorCategoryInfo { id: "github".into(), label: "GitHub".into(), desc: "网页、仓库克隆与 Release 下载，无需系统代理。".into(), recommended: "gh-proxy-com".into(), official: "official".into() },
            MirrorCategoryInfo { id: "python".into(), label: "Python / uv".into(), desc: "pip、uv 与终端里的包安装索引。".into(), recommended: "tsinghua".into(), official: "official".into() },
            MirrorCategoryInfo { id: "node".into(), label: "Node.js".into(), desc: "npm / pnpm / yarn 的 registry。".into(), recommended: "npmmirror".into(), official: "official".into() },
            MirrorCategoryInfo { id: "rust".into(), label: "Rust".into(), desc: "rustup 工具链下载源；crates.io 索引保持默认。".into(), recommended: "rsproxy".into(), official: "official".into() },
            MirrorCategoryInfo { id: "go".into(), label: "Go".into(), desc: "GOPROXY 与校验和数据库。".into(), recommended: "goproxy-cn".into(), official: "official".into() },
            MirrorCategoryInfo { id: "huggingface".into(), label: "Hugging Face".into(), desc: "模型仓库与权重下载；对本应用模型库同样生效。".into(), recommended: "hf-mirror".into(), official: "official".into() },
        ],
        presets: vec![
            // Homebrew
            p("homebrew", "ustc", "中科大 USTC", "国内稳定，仓库与 bottles 都齐全。", "https://mirrors.ustc.edu.cn/", "https://mirrors.ustc.edu.cn/homebrew-bottles/", &[
                ("HOMEBREW_BREW_GIT_REMOTE", "https://mirrors.ustc.edu.cn/brew.git"),
                ("HOMEBREW_CORE_GIT_REMOTE", "https://mirrors.ustc.edu.cn/homebrew-core.git"),
                ("HOMEBREW_API_DOMAIN", "https://mirrors.ustc.edu.cn/homebrew-bottles/api"),
                ("HOMEBREW_BOTTLE_DOMAIN", "https://mirrors.ustc.edu.cn/homebrew-bottles"),
            ]),
            p("homebrew", "tsinghua", "清华大学", "另一条常用国内线路，可与 USTC 互为备选。", "https://mirrors.tuna.tsinghua.edu.cn/", "https://mirrors.tuna.tsinghua.edu.cn/homebrew-bottles/", &[
                ("HOMEBREW_BREW_GIT_REMOTE", "https://mirrors.tuna.tsinghua.edu.cn/git/homebrew/brew.git"),
                ("HOMEBREW_CORE_GIT_REMOTE", "https://mirrors.tuna.tsinghua.edu.cn/git/homebrew/homebrew-core.git"),
                ("HOMEBREW_API_DOMAIN", "https://mirrors.tuna.tsinghua.edu.cn/homebrew-bottles/api"),
                ("HOMEBREW_BOTTLE_DOMAIN", "https://mirrors.tuna.tsinghua.edu.cn/homebrew-bottles"),
            ]),
            p("homebrew", "official", "官方源", "恢复 Homebrew 官方仓库与 CDN。", "https://brew.sh/", "https://formulae.brew.sh/", &[]),
            // GitHub：gh-proxy.com 是实测唯一能代理「网页 + Raw + Release + Clone」的前缀。
            // ghfast.top / ghproxy.net 仅对 Raw / Release 返回 200，网页会被 403，故不作为默认。
            // 注意：该网关不代理 github.com 首页（返回 404），测速必须用真实仓库页。
            p("github", "gh-proxy-com", "gh-proxy.com", "推荐。仓库页、Raw、Release、Clone 全能加速，无需系统代理。", "https://gh-proxy.com/", "https://gh-proxy.com/https://github.com/octocat/Hello-World", &[("GIT_GITHUB_PROXY", "https://gh-proxy.com")]),
            p("github", "ghfast-top", "ghfast.top", "仅适合 Raw / Release 下载；网页会 403。", "https://ghfast.top/", "https://ghfast.top/https://raw.githubusercontent.com/octocat/Hello-World/master/README", &[("GIT_GITHUB_PROXY", "https://ghfast.top")]),
            p("github", "ghproxy-net", "ghproxy.net", "仅适合 Raw / Release 下载；网页会 403。", "https://ghproxy.net/", "https://ghproxy.net/https://raw.githubusercontent.com/octocat/Hello-World/master/README", &[("GIT_GITHUB_PROXY", "https://ghproxy.net")]),
            p("github", "official", "直连官方", "不做改写，适合已有代理或海外网络。", "https://github.com/", "https://github.com/", &[]),
            // Python
            p("python", "tsinghua", "清华大学", "pip / uv 国内常用索引。", "https://pypi.tuna.tsinghua.edu.cn/simple", "https://pypi.tuna.tsinghua.edu.cn/simple/", &[
                ("PIP_INDEX_URL", "https://pypi.tuna.tsinghua.edu.cn/simple"),
                ("UV_DEFAULT_INDEX", "https://pypi.tuna.tsinghua.edu.cn/simple"),
            ]),
            p("python", "ustc", "中科大 USTC", "备选 PyPI 镜像。", "https://mirrors.ustc.edu.cn/pypi/simple", "https://mirrors.ustc.edu.cn/pypi/simple/", &[
                ("PIP_INDEX_URL", "https://mirrors.ustc.edu.cn/pypi/simple"),
                ("UV_DEFAULT_INDEX", "https://mirrors.ustc.edu.cn/pypi/simple"),
            ]),
            p("python", "official", "PyPI 官方", "恢复 pypi.org。", "https://pypi.org/", "https://pypi.org/simple/", &[]),
            // Node
            p("node", "npmmirror", "npmmirror", "国内 npm registry。", "https://registry.npmmirror.com/", "https://registry.npmmirror.com/", &[("NPM_CONFIG_REGISTRY", "https://registry.npmmirror.com/")]),
            p("node", "official", "npm 官方", "恢复 registry.npmjs.org。", "https://www.npmjs.com/", "https://registry.npmjs.org/", &[]),
            // Rust
            p("rust", "rsproxy", "rsproxy.cn", "rustup 工具链镜像。", "https://rsproxy.cn/", "https://rsproxy.cn/", &[
                ("RUSTUP_DIST_SERVER", "https://rsproxy.cn"),
                ("RUSTUP_UPDATE_ROOT", "https://rsproxy.cn/rustup"),
            ]),
            p("rust", "tsinghua", "清华大学", "备选 rustup 镜像。", "https://mirrors.tuna.tsinghua.edu.cn/rustup", "https://mirrors.tuna.tsinghua.edu.cn/rustup/", &[
                ("RUSTUP_DIST_SERVER", "https://mirrors.tuna.tsinghua.edu.cn/rustup"),
                ("RUSTUP_UPDATE_ROOT", "https://mirrors.tuna.tsinghua.edu.cn/rustup/rustup"),
            ]),
            p("rust", "official", "官方源", "恢复 static.rust-lang.org。", "https://www.rust-lang.org/", "https://static.rust-lang.org/", &[]),
            // Go
            p("go", "goproxy-cn", "goproxy.cn", "国内 Go 模块代理。", "https://goproxy.cn/", "https://goproxy.cn/", &[
                ("GOPROXY", "https://goproxy.cn,direct"),
                ("GOSUMDB", "sum.golang.google.cn"),
            ]),
            p("go", "aliyun", "阿里云", "备选 Go 模块代理。", "https://mirrors.aliyun.com/goproxy/", "https://mirrors.aliyun.com/goproxy/", &[
                ("GOPROXY", "https://mirrors.aliyun.com/goproxy/,direct"),
                ("GOSUMDB", "sum.golang.google.cn"),
            ]),
            p("go", "official", "官方源", "恢复 proxy.golang.org。", "https://proxy.golang.org/", "https://proxy.golang.org/", &[]),
            // Hugging Face
            p("huggingface", "hf-mirror", "hf-mirror.com", "国内模型仓库镜像，对本应用模型库也生效。", "https://hf-mirror.com/", "https://hf-mirror.com/", &[("HF_ENDPOINT", "https://hf-mirror.com")]),
            p("huggingface", "official", "官方源", "恢复 huggingface.co。", "https://huggingface.co/", "https://huggingface.co/", &[]),
        ],
        links: vec![
            link("GitHub", "代码与 Release", "https://github.com/"),
            link("ghproxy", "加速前缀说明", "https://ghproxy.net/"),
            link("USTC 镜像站", "Homebrew / PyPI", "https://mirrors.ustc.edu.cn/"),
            link("清华镜像站", "Homebrew / PyPI / Rust", "https://mirrors.tuna.tsinghua.edu.cn/"),
            link("hf-mirror", "模型仓库镜像", "https://hf-mirror.com/"),
            link("npmmirror", "Node registry", "https://registry.npmmirror.com/"),
            link("rsproxy", "Rust 工具链", "https://rsproxy.cn/"),
            link("goproxy.cn", "Go 模块代理", "https://goproxy.cn/"),
        ],
    })
}

pub fn catalog() -> MirrorCatalog {
    catalog_data().clone()
}

fn find_preset(category: &str, id: &str) -> Option<&'static MirrorPreset> {
    catalog_data().presets.iter().find(|p| p.category == category && p.id == id)
}

fn valid_url(raw: &str) -> AppResult<String> {
    let url = reqwest::Url::parse(raw.trim())
        .map_err(|_| AppError::Config("镜像地址必须是完整的 http/https URL".into()))?;
    match url.scheme() {
        "http" | "https" if url.username().is_empty() && url.password().is_none() => Ok(raw.trim().trim_end_matches('/').to_string()),
        _ => Err(AppError::Config("镜像地址只允许 http/https，且不能带账号密码".into())),
    }
}

/// 类别当前选中的 id；未知 id 回退到推荐源，避免旧配置/手改配置导致空值。
fn selected(config: &MirrorConfig, category: &str) -> String {
    let id = match category {
        "homebrew" => config.homebrew.clone(),
        "github" => config.github.clone(),
        "python" => config.python.clone(),
        "node" => config.node.clone(),
        "rust" => config.rust.clone(),
        "go" => config.go.clone(),
        "huggingface" => config.huggingface.clone(),
        _ => String::new(),
    };
    if find_preset(category, &id).is_some() || id == "custom" { id } else { "official".into() }
}

pub fn preset_for(config: &MirrorConfig, category: &str) -> Option<&'static MirrorPreset> {
    find_preset(category, &selected(config, category))
}

fn custom_values(category: &str, base: &str) -> BTreeMap<String, String> {
    let base = base.trim_end_matches('/');
    match category {
        "github" => BTreeMap::from([("GIT_GITHUB_PROXY".into(), base.into())]),
        "python" => BTreeMap::from([
            ("PIP_INDEX_URL".into(), format!("{base}/simple")),
            ("UV_DEFAULT_INDEX".into(), format!("{base}/simple")),
        ]),
        "node" => BTreeMap::from([("NPM_CONFIG_REGISTRY".into(), format!("{base}/"))]),
        "rust" => BTreeMap::from([
            ("RUSTUP_DIST_SERVER".into(), base.into()),
            ("RUSTUP_UPDATE_ROOT".into(), format!("{base}/rustup")),
        ]),
        "go" => BTreeMap::from([("GOPROXY".into(), format!("{base},direct")), ("GOSUMDB".into(), "sum.golang.google.cn".into())]),
        "huggingface" => BTreeMap::from([("HF_ENDPOINT".into(), base.into())]),
        // Homebrew 的 git 仓库不能简单替换 base，自定义时只改 bottles/api。
        "homebrew" => BTreeMap::from([
            ("HOMEBREW_BOTTLE_DOMAIN".into(), base.into()),
            ("HOMEBREW_API_DOMAIN".into(), format!("{base}/api")),
        ]),
        _ => BTreeMap::new(),
    }
}

/// 计算实际要写入的环境变量；空值表示需要 unset。
pub fn resolved_values(config: &MirrorConfig) -> AppResult<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for category in CATEGORY_IDS {
        let id = selected(config, category);
        let mut values = if id == "custom" {
            let raw = config.custom.get(category).map(String::as_str).unwrap_or("");
            if raw.trim().is_empty() {
                return Err(AppError::Config(format!("{category} 选择了自定义源但未填写地址")));
            }
            custom_values(category, &valid_url(raw)?)
        } else {
            find_preset(category, &id).map(|p| p.values.clone()).unwrap_or_default()
        };
        for (key, key_list) in CATEGORY_ENV_KEYS {
            if key != category { continue }
            for name in key_list {
                values.entry((*name).to_string()).or_insert_with(String::new);
            }
        }
        for (key, value) in values {
            // 官方源没有值：显式 unset，避免旧 export 继续生效。
            out.insert(key, value);
        }
    }
    out.insert("HOMEBREW_NO_AUTO_UPDATE".into(), if config.no_auto_update { "1".to_string() } else { String::new() });
    out.insert("HOMEBREW_NO_ENV_HINTS".into(), if config.no_env_hints { "1".to_string() } else { String::new() });
    Ok(out)
}

fn shell_kind(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if lower.contains("fish") { "fish" }
    else if lower.contains("zsh") { "zsh" }
    else if lower.contains("bash") { "bash" }
    else { "sh" }
}

fn expand_tilde(raw: &str, home: &Path) -> PathBuf {
    if raw == "~" { return home.to_path_buf() }
    if let Some(rest) = raw.strip_prefix("~/") { return home.join(rest) }
    PathBuf::from(raw)
}

pub fn resolve_shell_path(config: &MirrorConfig, home: &Path) -> PathBuf {
    if !config.shell_path.trim().is_empty() {
        return expand_tilde(config.shell_path.trim(), home);
    }
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
    let name = Path::new(&shell).file_name().and_then(|s| s.to_str()).unwrap_or("zsh");
    match shell_kind(name) {
        "fish" => home.join(".config/fish/config.fish"),
        "bash" => home.join(".bashrc"),
        "sh" => home.join(".profile"),
        _ => home.join(".zshrc"),
    }
}

fn quote_shell(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"").replace('$', "\\$").replace('`', "\\`")
}

fn valid_env_key(key: &str) -> bool {
    let mut chars = key.chars();
    matches!(chars.next(), Some('A'..='Z'))
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// 生成托管区块；只写入校验过的 KEY=VALUE，不把任意文本拼进 shell。
pub fn build_shell_block(config: &MirrorConfig) -> AppResult<String> {
    let values = resolved_values(config)?;
    let shell_name = if !config.shell_path.trim().is_empty() {
        Path::new(config.shell_path.trim()).file_name().and_then(|s| s.to_str()).unwrap_or("zsh").to_string()
    } else {
        std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into())
    };
    let fish = shell_kind(&shell_name) == "fish";
    let mut lines = vec![
        BEGIN.to_string(),
        "# 由 ForU「网络与换源」管理；请勿手动修改此区块。".into(),
    ];
    for (key, value) in values {
        if !valid_env_key(&key) {
            return Err(AppError::Config(format!("拒绝写入非法环境变量名: {key}")));
        }
        if value.is_empty() {
            lines.push(if fish { format!("set -e {key}") } else { format!("unset {key}") });
        } else {
            lines.push(if fish {
                format!("set -gx {key} \"{}\"", quote_shell(&value))
            } else {
                format!("export {key}=\"{}\"", quote_shell(&value))
            });
        }
    }
    lines.push(END.to_string());
    Ok(lines.join("\n") + "\n")
}

/// 只替换托管区块，其余内容逐字节保留；没有区块时追加到末尾。
pub fn upsert_block(original: &str, block: &str) -> AppResult<String> {
    let begin = original.find(BEGIN);
    let end = original.find(END);
    match (begin, end) {
        (Some(b), Some(e)) if b < e => {
            let tail_start = e + END.len();
            let mut out = String::new();
            out.push_str(&original[..b]);
            out.push_str(block);
            if !block.ends_with('\n') { out.push('\n') }
            out.push_str(&original[tail_start..].trim_start_matches('\n'));
            Ok(out)
        }
        (None, None) => {
            let mut out = original.to_string();
            if !out.is_empty() && !out.ends_with('\n') { out.push('\n') }
            if !out.is_empty() { out.push('\n') }
            out.push_str(block);
            if !block.ends_with('\n') { out.push('\n') }
            Ok(out)
        }
        _ => Err(AppError::Config("托管标记不完整，已停止写入以避免破坏配置文件".into())),
    }
}

pub fn remove_block(original: &str) -> AppResult<String> {
    let begin = original.find(BEGIN);
    let end = original.find(END);
    match (begin, end) {
        (Some(b), Some(e)) if b < e => {
            let tail_start = e + END.len();
            let mut out = String::new();
            out.push_str(&original[..b]);
            out.push_str(&original[tail_start..].trim_start_matches('\n'));
            Ok(out)
        }
        (None, None) => Ok(original.to_string()),
        _ => Err(AppError::Config("托管标记不完整，已停止回滚以避免破坏配置文件".into())),
    }
}

fn outside_block(original: &str) -> String {
    remove_block(original).unwrap_or_else(|_| original.to_string())
}

fn detect_conflicts(shell_text: &str, git_text: &str, values: &BTreeMap<String, String>) -> Vec<String> {
    let mut conflicts = Vec::new();
    let shell = outside_block(shell_text);
    for key in values.keys() {
        if !valid_env_key(key) { continue }
        let hit = shell.lines().any(|line| {
            let t = line.trim();
            t.starts_with(&format!("export {key}="))
                || t.starts_with(&format!("set -gx {key} "))
                || t.starts_with(&format!("set -gx {key}="))
        });
        if hit {
            conflicts.push(format!("{key} 已在 Shell 配置中手动设置；应用后 ForU 托管区块会覆盖它（原行保留）。"));
        }
    }
    let git = outside_block(git_text);
    if git.lines().any(|line| line.contains("insteadOf") && line.contains("github.com")) {
        conflicts.push("~/.gitconfig 已有 GitHub insteadOf 规则；应用后 ForU 托管区块优先级更高。".into());
    }
    conflicts
}

fn brew_git_urls(config: &MirrorConfig) -> (String, String, String) {
    match selected(config, "homebrew").as_str() {
        "ustc" => (
            "https://mirrors.ustc.edu.cn/brew.git".into(),
            "https://mirrors.ustc.edu.cn/homebrew-core.git".into(),
            "https://mirrors.ustc.edu.cn/homebrew-cask.git".into(),
        ),
        "tsinghua" => (
            "https://mirrors.tuna.tsinghua.edu.cn/git/homebrew/brew.git".into(),
            "https://mirrors.tuna.tsinghua.edu.cn/git/homebrew/homebrew-core.git".into(),
            "https://mirrors.tuna.tsinghua.edu.cn/git/homebrew/homebrew-cask.git".into(),
        ),
        _ => (
            "https://github.com/Homebrew/brew.git".into(),
            "https://github.com/Homebrew/homebrew-core.git".into(),
            "https://github.com/Homebrew/homebrew-cask.git".into(),
        ),
    }
}

fn github_prefix(config: &MirrorConfig) -> String {
    if selected(config, "github") == "custom" {
        config.custom.get("github").map(|v| valid_url(v).unwrap_or_default()).unwrap_or_default()
    } else {
        preset_for(config, "github").and_then(|p| p.values.get("GIT_GITHUB_PROXY")).cloned().unwrap_or_default()
    }
}

fn managed_git_file(data_dir: &Path) -> PathBuf {
    data_dir.join("mirrors").join("gitconfig")
}

fn build_git_file(config: &MirrorConfig) -> String {
    let prefix = github_prefix(config);
    let mut lines = vec!["# 由 ForU「网络与换源」管理；请勿手动修改。".to_string()];
    if !prefix.is_empty() {
        lines.push(format!("[url \"{}/https://github.com/\"]", prefix.trim_end_matches('/')));
        lines.push("\tinsteadOf = https://github.com/".into());
        if config.git_ssh_rewrite {
            lines.push("\tinsteadOf = git@github.com:".into());
        }
    }
    lines.join("\n") + "\n"
}

fn build_git_include(data_dir: &Path) -> String {
    let path = managed_git_file(data_dir);
    format!("{BEGIN}\n# 由 ForU「网络与换源」管理；请勿手动修改此区块。\n[include]\n\tpath = {}\n{END}\n", path.display())
}

pub fn build_plan(config: &MirrorConfig, home: &Path, data_dir: &Path) -> AppResult<MirrorPlan> {
    let shell_path = resolve_shell_path(config, home);
    let shell_name = Path::new(&shell_path).file_name().and_then(|s| s.to_str()).unwrap_or("zsh").to_string();
    let values = resolved_values(config)?;
    let mut env_lines = Vec::new();
    let mut removals = Vec::new();
    for (key, value) in &values {
        if value.is_empty() { removals.push(key.clone()) } else { env_lines.push((key.clone(), value.clone())) }
    }
    let shell_snippet = build_shell_block(config)?;
    let shell_text = std::fs::read_to_string(&shell_path).unwrap_or_default();
    let git_text = std::fs::read_to_string(home.join(".gitconfig")).unwrap_or_default();
    let conflicts = detect_conflicts(&shell_text, &git_text, &values);

    let has_proxy = !github_prefix(config).is_empty();
    let git_snippet = if config.manage_git && has_proxy { build_git_include(data_dir) } else { String::new() };
    let git_file_snippet = if config.manage_git && has_proxy { build_git_file(config) } else { String::new() };

    let mut brew_commands = Vec::new();
    if config.manage_brew_remote {
        let (brew, core, cask) = brew_git_urls(config);
        brew_commands.push(format!("git -C <brew>/Homebrew remote set-url origin {brew}"));
        brew_commands.push(format!("git -C <brew>/Homebrew/Library/Taps/homebrew/homebrew-core remote set-url origin {core}"));
        brew_commands.push(format!("git -C <brew>/Homebrew/Library/Taps/homebrew/homebrew-cask remote set-url origin {cask}"));
    }

    let mut preview = format!("# 1. Shell 配置：{}\n{}\n", shell_path.display(), shell_snippet);
    if config.manage_git {
        if has_proxy {
            preview.push_str(&format!("# 2. ~/.gitconfig 托管区块\n{git_snippet}\n# 3. ForU 托管 gitconfig\n{git_file_snippet}"));
        } else {
            preview.push_str("# 2. ~/.gitconfig：移除 ForU 托管区块（恢复直连）\n");
        }
    }
    if !brew_commands.is_empty() {
        preview.push_str("# 4. Homebrew 仓库远端\n");
        for cmd in &brew_commands { preview.push_str(cmd); preview.push('\n'); }
    }
    if !conflicts.is_empty() {
        preview.push_str("# 注意：检测到既有配置冲突，详见页面提示。\n");
    }

    Ok(MirrorPlan {
        shell_path: shell_path.display().to_string(),
        shell_name,
        env_lines,
        removals,
        shell_snippet,
        git_snippet,
        git_file_snippet,
        brew_commands,
        conflicts,
        preview,
        needs_restart_shell: true,
    })
}

pub fn load_config(conn: &rusqlite::Connection) -> MirrorConfig {
    crate::infra::db::kv_get(conn, CONFIG_KEY)
        .ok().flatten()
        .and_then(|raw| serde_json::from_str::<MirrorConfig>(&raw).ok())
        .unwrap_or_default()
}

fn save_config(conn: &rusqlite::Connection, config: &MirrorConfig) -> AppResult<()> {
    crate::infra::db::kv_set(conn, CONFIG_KEY, &serde_json::to_string(config)?)
}

pub fn load_history(conn: &rusqlite::Connection) -> Vec<MirrorHistoryEntry> {
    crate::infra::db::kv_get(conn, HISTORY_KEY)
        .ok().flatten()
        .and_then(|raw| serde_json::from_str::<Vec<MirrorHistoryEntry>>(&raw).ok())
        .unwrap_or_default()
}

fn save_history(conn: &rusqlite::Connection, history: &[MirrorHistoryEntry]) -> AppResult<()> {
    crate::infra::db::kv_set(conn, HISTORY_KEY, &serde_json::to_string(history)?)
}

fn run_command(program: &str, args: &[&str]) -> (bool, String) {
    let output = Command::new(program)
        .args(args)
        .env("PATH", crate::engine::services::augmented_path())
        .output();
    match output {
        Ok(out) => {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            if out.status.success() { (true, text) } else { (false, if err.is_empty() { text } else { err }) }
        }
        Err(e) => (false, e.to_string()),
    }
}

fn brew_prefix() -> Option<PathBuf> {
    let (ok, out) = run_command("brew", &["--prefix"]);
    if ok && !out.is_empty() { Some(PathBuf::from(out.lines().next().unwrap_or(&out).trim())) } else { None }
}

fn brew_cache_path() -> Option<PathBuf> {
    let (ok, out) = run_command("brew", &["--cache"]);
    if ok && !out.is_empty() { Some(PathBuf::from(out.lines().next().unwrap_or(&out).trim())) } else { None }
}

pub fn brew_remotes() -> BTreeMap<String, String> {
    brew_remotes_with_prefix(brew_prefix().as_deref())
}

fn brew_remotes_with_prefix(prefix: Option<&Path>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(prefix) = prefix else { return out };
    let repos = [
        ("brew", prefix.join("Homebrew")),
        ("core", prefix.join("Homebrew/Library/Taps/homebrew/homebrew-core")),
        ("cask", prefix.join("Homebrew/Library/Taps/homebrew/homebrew-cask")),
    ];
    for (key, path) in repos {
        if !path.is_dir() { continue }
        let (ok, url) = run_command("git", &["-C", &path.display().to_string(), "remote", "get-url", "origin"]);
        if ok && !url.is_empty() { out.insert(key.into(), url); }
    }
    out
}

fn set_brew_remotes(config: &MirrorConfig) -> Vec<MirrorAction> {
    let mut actions = Vec::new();
    let Some(prefix) = brew_prefix() else {
        actions.push(MirrorAction { step: "Homebrew 远端".into(), status: "skipped".into(), detail: "未检测到 brew 命令".into() });
        return actions;
    };
    let (brew, core, cask) = brew_git_urls(config);
    let repos = [
        ("brew 仓库", prefix.join("Homebrew"), brew),
        ("homebrew-core", prefix.join("Homebrew/Library/Taps/homebrew/homebrew-core"), core),
        ("homebrew-cask", prefix.join("Homebrew/Library/Taps/homebrew/homebrew-cask"), cask),
    ];
    for (label, path, url) in repos {
        if !path.is_dir() {
            actions.push(MirrorAction { step: label.into(), status: "skipped".into(), detail: "本机未 tap 此仓库".into() });
            continue;
        }
        let (ok, detail) = run_command("git", &["-C", &path.display().to_string(), "remote", "set-url", "origin", &url]);
        actions.push(MirrorAction {
            step: label.into(),
            status: if ok { "ok" } else { "failed" }.into(),
            detail: if ok { url } else { detail },
        });
    }
    actions
}

fn restore_brew_remotes(remotes: &BTreeMap<String, String>) -> Vec<MirrorAction> {
    let mut actions = Vec::new();
    let Some(prefix) = brew_prefix() else { return actions };
    let paths = [
        ("brew", prefix.join("Homebrew")),
        ("core", prefix.join("Homebrew/Library/Taps/homebrew/homebrew-core")),
        ("cask", prefix.join("Homebrew/Library/Taps/homebrew/homebrew-cask")),
    ];
    for (key, path) in paths {
        let Some(url) = remotes.get(key) else { continue };
        if !path.is_dir() { continue }
        let (ok, detail) = run_command("git", &["-C", &path.display().to_string(), "remote", "set-url", "origin", url]);
        actions.push(MirrorAction {
            step: format!("恢复 {key} 远端"),
            status: if ok { "ok" } else { "failed" }.into(),
            detail: if ok { url.clone() } else { detail },
        });
    }
    actions
}

fn backup_file(source: &Path, backup_dir: &Path) -> AppResult<Option<String>> {
    if !source.exists() { return Ok(None) }
    let file_name = source.file_name().and_then(|s| s.to_str()).unwrap_or("config");
    let target = backup_dir.join(file_name);
    std::fs::copy(source, &target)?;
    Ok(Some(target.display().to_string()))
}

fn sync_runtime(conn: &rusqlite::Connection, config: &MirrorConfig) -> AppResult<()> {
    let mut rt = crate::engine::registry::load_runtime_config(conn);
    match selected(config, "python").as_str() {
        "tsinghua" => { rt.pip_index = "tsinghua".into(); rt.pip_custom.clear(); }
        "ustc" => { rt.pip_index = "custom".into(); rt.pip_custom = "https://mirrors.ustc.edu.cn/pypi/simple".into(); }
        "official" => { rt.pip_index = "official".into(); rt.pip_custom.clear(); }
        "custom" => {
            rt.pip_index = "custom".into();
            rt.pip_custom = config.custom.get("python").cloned().unwrap_or_default();
        }
        _ => {}
    }
    rt.github_proxy = github_prefix(config);
    rt.hf_prefer_mirror = selected(config, "huggingface") == "hf-mirror"
        || (selected(config, "huggingface") == "custom"
            && config.custom.get("huggingface").map(|v| v.contains("hf-mirror")).unwrap_or(false));
    crate::engine::registry::set_runtime_config(rt.clone());
    crate::infra::db::kv_set(conn, crate::engine::registry::RUNTIME_CONFIG_KEY, &serde_json::to_string(&rt)?)
}

pub fn apply_files(config: &MirrorConfig, home: &Path, data_dir: &Path) -> AppResult<MirrorApplyFiles> {
    // 自定义地址先校验，避免把半成品写进用户配置。
    for category in CATEGORY_IDS {
        if selected(config, category) == "custom" {
            let raw = config.custom.get(category).map(String::as_str).unwrap_or("");
            if raw.trim().is_empty() { return Err(AppError::Config(format!("{category} 的自定义地址不能为空"))) }
            valid_url(raw)?;
        }
    }
    let plan = build_plan(config, home, data_dir)?;
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S-%3f").to_string();
    let backup_dir = data_dir.join("mirrors").join("backups").join(&stamp);
    std::fs::create_dir_all(&backup_dir)?;

    let shell_path = PathBuf::from(&plan.shell_path);
    let git_path = home.join(".gitconfig");
    let previous_brew_remotes = brew_remotes();
    let mut actions = Vec::new();

    if let Some(path) = backup_file(&shell_path, &backup_dir)? {
        actions.push(MirrorAction { step: "备份 Shell 配置".into(), status: "ok".into(), detail: path });
    } else {
        actions.push(MirrorAction { step: "备份 Shell 配置".into(), status: "skipped".into(), detail: "文件不存在，将新建".into() });
    }
    if config.manage_git {
        if let Some(path) = backup_file(&git_path, &backup_dir)? {
            actions.push(MirrorAction { step: "备份 Git 配置".into(), status: "ok".into(), detail: path });
        } else {
            actions.push(MirrorAction { step: "备份 Git 配置".into(), status: "skipped".into(), detail: "文件不存在，将新建".into() });
        }
    }

    if config.manage_shell {
        let current = std::fs::read_to_string(&shell_path).unwrap_or_default();
        let next = upsert_block(&current, &plan.shell_snippet)?;
        if let Some(parent) = shell_path.parent() { std::fs::create_dir_all(parent)? }
        std::fs::write(&shell_path, next)?;
        actions.push(MirrorAction { step: "写入 Shell 环境变量".into(), status: "ok".into(), detail: shell_path.display().to_string() });
    } else {
        actions.push(MirrorAction { step: "写入 Shell 环境变量".into(), status: "skipped".into(), detail: "未启用".into() });
    }

    if config.manage_git {
        let managed = managed_git_file(data_dir);
        if let Some(parent) = managed.parent() { std::fs::create_dir_all(parent)? }
        std::fs::write(&managed, &plan.git_file_snippet)?;
        let current = std::fs::read_to_string(&git_path).unwrap_or_default();
        let next = if plan.git_snippet.is_empty() { remove_block(&current)? } else { upsert_block(&current, &plan.git_snippet)? };
        std::fs::write(&git_path, next)?;
        actions.push(MirrorAction { step: "Git GitHub 代理".into(), status: "ok".into(), detail: if plan.git_snippet.is_empty() { "已恢复直连".into() } else { managed.display().to_string() } });
    } else {
        actions.push(MirrorAction { step: "Git GitHub 代理".into(), status: "skipped".into(), detail: "未启用".into() });
    }

    if config.manage_brew_remote {
        actions.extend(set_brew_remotes(config));
    } else {
        actions.push(MirrorAction { step: "Homebrew 远端".into(), status: "skipped".into(), detail: "未启用".into() });
    }

    Ok(MirrorApplyFiles {
        actions,
        backup_dir,
        shell_path: plan.shell_path,
        shell_name: plan.shell_name,
        env_count: plan.env_lines.len(),
        previous_brew_remotes,
    })
}

pub fn persist_apply(
    conn: &rusqlite::Connection,
    config: &MirrorConfig,
    files: &MirrorApplyFiles,
) -> AppResult<MirrorApplyResult> {
    let mut actions = files.actions.clone();
    if config.sync_runtime {
        match sync_runtime(conn, config) {
            Ok(()) => actions.push(MirrorAction { step: "同步应用内下载源".into(), status: "ok".into(), detail: "运行时中心配置已更新".into() }),
            Err(error) => actions.push(MirrorAction { step: "同步应用内下载源".into(), status: "failed".into(), detail: error.to_string() }),
        }
    } else {
        actions.push(MirrorAction { step: "同步应用内下载源".into(), status: "skipped".into(), detail: "未启用".into() });
    }

    save_config(conn, config)?;
    let mut history = load_history(conn);
    let entry = MirrorHistoryEntry {
        id: chrono::Utc::now().timestamp_millis().to_string(),
        applied_at: chrono::Local::now().to_rfc3339(),
        config: config.clone(),
        backup_dir: files.backup_dir.display().to_string(),
        shell_path: files.shell_path.clone(),
        brew_remotes: files.previous_brew_remotes.clone(),
        summary: format!("{} · {}", files.shell_name, files.env_count),
        restored_at: None,
    };
    history.insert(0, entry.clone());
    history.truncate(HISTORY_LIMIT);
    save_history(conn, &history)?;

    Ok(MirrorApplyResult {
        actions,
        backup_dir: files.backup_dir.display().to_string(),
        history_id: entry.id,
        config: config.clone(),
    })
}

pub fn latest_restore(conn: &rusqlite::Connection) -> AppResult<MirrorHistoryEntry> {
    let history = load_history(conn);
    history.into_iter().find(|h| h.restored_at.is_none())
        .ok_or_else(|| AppError::Config("没有可回滚的换源记录".into()))
}

pub fn restore_files(entry: &MirrorHistoryEntry, home: &Path, data_dir: &Path) -> AppResult<Vec<MirrorAction>> {
    let mut actions = Vec::new();
    let shell_path = if entry.shell_path.trim().is_empty() {
        resolve_shell_path(&entry.config, home)
    } else {
        PathBuf::from(&entry.shell_path)
    };
    if shell_path.exists() {
        let current = std::fs::read_to_string(&shell_path)?;
        std::fs::write(&shell_path, remove_block(&current)?)?;
        actions.push(MirrorAction { step: "移除 Shell 托管区块".into(), status: "ok".into(), detail: shell_path.display().to_string() });
    }
    let git_path = home.join(".gitconfig");
    if git_path.exists() {
        let current = std::fs::read_to_string(&git_path)?;
        std::fs::write(&git_path, remove_block(&current)?)?;
        actions.push(MirrorAction { step: "移除 Git 托管区块".into(), status: "ok".into(), detail: git_path.display().to_string() });
    }
    let managed = managed_git_file(data_dir);
    if managed.exists() { let _ = std::fs::remove_file(&managed); }
    actions.extend(restore_brew_remotes(&entry.brew_remotes));
    Ok(actions)
}

pub fn mark_restored(conn: &rusqlite::Connection, id: &str) -> AppResult<()> {
    let mut history = load_history(conn);
    let Some(entry) = history.iter_mut().find(|item| item.id == id) else {
        return Err(AppError::Config("回滚记录已不存在".into()));
    };
    entry.restored_at = Some(chrono::Local::now().to_rfc3339());
    save_history(conn, &history)
}

fn home_of(home: &Path) -> AppResult<PathBuf> {
    dirs::home_dir().ok_or_else(|| AppError::Config("无法定位用户主目录".into())).or_else(|_| Ok(home.to_path_buf()))
}

pub fn load_status_snapshot(conn: &rusqlite::Connection) -> MirrorStatusSnapshot {
    let config = load_config(conn);
    let latest = load_history(conn).into_iter().next();
    MirrorStatusSnapshot {
        config,
        applied_at: latest.as_ref().map(|entry| entry.applied_at.clone()).unwrap_or_default(),
        restored_at: latest.and_then(|entry| entry.restored_at).unwrap_or_default(),
    }
}

pub fn status_system(snapshot: &MirrorStatusSnapshot, home: &Path, data_dir: &Path) -> AppResult<MirrorStatus> {
    let shell_path = resolve_shell_path(&snapshot.config, home);
    let shell_text = std::fs::read_to_string(&shell_path).unwrap_or_default();
    let git_text = std::fs::read_to_string(home.join(".gitconfig")).unwrap_or_default();
    let mut effective_env = BTreeMap::new();
    for (key, value) in resolved_values(&snapshot.config)? {
        if !value.is_empty() { effective_env.insert(key, value); }
    }
    let backup_count = std::fs::read_dir(data_dir.join("mirrors").join("backups"))
        .map(|rd| rd.count()).unwrap_or(0);
    let brew_prefix = brew_prefix();
    Ok(MirrorStatus {
        shell_path: shell_path.display().to_string(),
        shell_exists: shell_path.exists(),
        managed_block: shell_text.contains(BEGIN),
        git_managed: git_text.contains(BEGIN),
        brew_installed: brew_prefix.is_some(),
        brew_prefix: brew_prefix.as_ref().map(|p| p.display().to_string()).unwrap_or_default(),
        brew_remotes: brew_remotes_with_prefix(brew_prefix.as_deref()),
        effective_env,
        config: snapshot.config.clone(),
        applied_at: snapshot.applied_at.clone(),
        backup_count,
        restored_at: snapshot.restored_at.clone(),
    })
}

fn dir_size(path: &Path) -> (u64, usize) {
    let Ok(meta) = std::fs::symlink_metadata(path) else { return (0, 0) };
    if meta.is_file() { return (meta.len(), 1) }
    if !meta.is_dir() { return (0, 0) }
    let mut bytes = 0;
    let mut count = 0;
    let Ok(entries) = std::fs::read_dir(path) else { return (0, 0) };
    for entry in entries.flatten() {
        let p = entry.path();
        if let Ok(m) = std::fs::symlink_metadata(&p) {
            if m.file_type().is_symlink() { continue }
        }
        let (b, c) = dir_size(&p);
        bytes += b;
        count += c;
    }
    (bytes, count)
}

pub fn cache_scan() -> AppResult<MirrorCacheInfo> {
    let Some(path) = brew_cache_path() else {
        return Err(AppError::Config("未检测到 Homebrew，无法读取缓存目录".into()));
    };
    let (bytes, file_count) = dir_size(&path);
    Ok(MirrorCacheInfo {
        path: path.display().to_string(),
        exists: path.exists(),
        bytes,
        file_count,
        note: "只包含缓存文件，删除不会影响已安装的软件。".into(),
    })
}

pub fn cache_clean(include_downloads: bool) -> AppResult<Vec<MirrorAction>> {
    let mut actions = Vec::new();
    let (ok, out) = run_command("brew", &["cleanup", "--prune=all"]);
    actions.push(MirrorAction {
        step: "brew cleanup --prune=all".into(),
        status: if ok { "ok" } else { "failed" }.into(),
        detail: if out.is_empty() { "完成".into() } else { out.lines().take(8).collect::<Vec<_>>().join(" · ") },
    });
    if !include_downloads { return Ok(actions) }

    let Some(cache) = brew_cache_path() else { return Ok(actions) };
    let downloads = cache.join("downloads");
    if !downloads.is_dir() { return Ok(actions) }
    // 只允许移动 brew 自己报告的缓存下的 downloads 目录。
    let home = home_of(&cache)?;
    if !downloads.starts_with(&home) || downloads.file_name().and_then(|s| s.to_str()) != Some("downloads") {
        return Err(AppError::Config("缓存路径校验失败，已拒绝清理".into()));
    }
    let trash = home.join(".Trash").join(format!("ForU-Homebrew-downloads-{}", chrono::Local::now().format("%Y%m%d-%H%M%S")));
    if let Some(parent) = trash.parent() { std::fs::create_dir_all(parent)? }
    let (ok, detail) = run_command("mv", &[&downloads.display().to_string(), &trash.display().to_string()]);
    actions.push(MirrorAction {
        step: "残留下载缓存移至废纸篓".into(),
        status: if ok { "ok" } else { "failed" }.into(),
        detail: if ok { trash.display().to_string() } else { detail },
    });
    Ok(actions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upsert_replaces_only_managed_block() {
        let original = "export KEEP=1\n# >>> FORU MIRRORS BEGIN >>>\nold\n# <<< FORU MIRRORS END <<<\nexport AFTER=2\n";
        let next = upsert_block(original, "# >>> FORU MIRRORS BEGIN >>>\nnew\n# <<< FORU MIRRORS END <<<\n").unwrap();
        assert!(next.contains("export KEEP=1"));
        assert!(next.contains("export AFTER=2"));
        assert!(next.contains("new"));
        assert!(!next.contains("old"));
        let removed = remove_block(&next).unwrap();
        assert!(!removed.contains("FORU MIRRORS"));
        assert!(removed.contains("export KEEP=1"));
    }

    #[test]
    fn upsert_appends_when_no_block() {
        let next = upsert_block("export A=1\n", "# >>> FORU MIRRORS BEGIN >>>\nx\n# <<< FORU MIRRORS END <<<\n").unwrap();
        assert!(next.starts_with("export A=1"));
        assert_eq!(next.matches(BEGIN).count(), 1);
    }

    #[test]
    fn broken_markers_are_rejected() {
        assert!(upsert_block("# >>> FORU MIRRORS BEGIN >>>\nx\n", "y\n").is_err());
        assert!(remove_block("# <<< FORU MIRRORS END <<<\n").is_err());
    }

    #[test]
    fn domestic_defaults_include_homebrew_and_hf() {
        let values = resolved_values(&MirrorConfig::default()).unwrap();
        assert_eq!(values.get("HOMEBREW_BOTTLE_DOMAIN").unwrap(), "https://mirrors.ustc.edu.cn/homebrew-bottles");
        assert_eq!(values.get("HF_ENDPOINT").unwrap(), "https://hf-mirror.com");
        assert_eq!(values.get("NPM_CONFIG_REGISTRY").unwrap(), "https://registry.npmmirror.com/");
        assert_eq!(values.get("HOMEBREW_NO_AUTO_UPDATE").unwrap(), "1");
    }

    #[test]
    fn official_homebrew_unsets_old_exports() {
        let mut config = MirrorConfig::default();
        config.homebrew = "official".into();
        let values = resolved_values(&config).unwrap();
        assert_eq!(values.get("HOMEBREW_BOTTLE_DOMAIN").unwrap(), "");
        let block = build_shell_block(&config).unwrap();
        assert!(block.contains("unset HOMEBREW_BOTTLE_DOMAIN"));
    }

    #[test]
    fn shell_values_are_escaped() {
        let mut config = MirrorConfig::default();
        config.github = "custom".into();
        config.custom.insert("github".into(), "https://proxy.example.com/a\"b".into());
        let block = build_shell_block(&config).unwrap();
        assert!(block.contains("a\\\"b"));
        assert!(block.contains("export GIT_GITHUB_PROXY"));
    }

    #[test]
    fn invalid_custom_url_is_rejected() {
        let mut config = MirrorConfig::default();
        config.node = "custom".into();
        config.custom.insert("node".into(), "javascript:alert(1)".into());
        assert!(resolved_values(&config).is_err());
    }

    #[test]
    fn conflicting_existing_export_is_reported() {
        let values = BTreeMap::from([("HF_ENDPOINT".into(), "https://hf-mirror.com".into())]);
        let conflicts = detect_conflicts("export HF_ENDPOINT=\"https://huggingface.co\"\n", "", &values);
        assert_eq!(conflicts.len(), 1);
        assert!(conflicts[0].contains("HF_ENDPOINT"));
    }

    #[test]
    fn git_rewrite_includes_ssh_when_enabled() {
        let mut config = MirrorConfig::default();
        assert!(!build_git_file(&config).contains("git@github.com:"));
        config.git_ssh_rewrite = true;
        assert!(build_git_file(&config).contains("insteadOf = git@github.com:"));
    }

    #[test]
    fn auto_accelerate_links_defaults_on_and_survives_serde() {
        let config = MirrorConfig::default();
        assert!(config.auto_accelerate_links);
        let raw = serde_json::to_string(&config).unwrap();
        assert!(raw.contains("\"autoAccelerateLinks\":true"));
        // 旧配置没有该字段时，反序列化应回退到默认值 true。
        let legacy = raw.replace(",\"autoAccelerateLinks\":true", "");
        let restored: MirrorConfig = serde_json::from_str(&legacy).unwrap();
        assert!(restored.auto_accelerate_links);
    }

    #[test]
    fn unknown_preset_falls_back_to_official() {
        let mut config = MirrorConfig::default();
        config.python = "does-not-exist".into();
        assert_eq!(resolved_values(&config).unwrap().get("PIP_INDEX_URL").unwrap(), "");
    }
}
