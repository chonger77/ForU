//! 后端注册表：可下载模型目录、推荐规则、sidecar 二进制解析（M2.4）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};

use serde::Serialize;

use crate::constants::{
    MLX_VLM_VERSION, MISTRALRS_VERSION, ONNX_GENAI_VERSION, RUNTIME_PROBE_TIMEOUT_SECS,
};
use crate::error::{AppError, AppResult};
use crate::platform::HardwareProfile;
use crate::types::RuntimeConfig;

pub const RUNTIME_CONFIG_KEY: &str = "runtime.config";

static RUNTIME_CONFIG: std::sync::OnceLock<RwLock<RuntimeConfig>> = std::sync::OnceLock::new();

/// 运行时配置的内存副本。加载模型时（manager）会读它，避免每次都查库。
pub fn runtime_config() -> &'static RwLock<RuntimeConfig> {
    RUNTIME_CONFIG.get_or_init(|| RwLock::new(RuntimeConfig::default()))
}

pub fn set_runtime_config(config: RuntimeConfig) {
    if let Ok(mut guard) = runtime_config().write() {
        *guard = config;
    }
}

/// 运行时版本/体积快照。
///
/// 「运行时中心」页打开时会对全部 5 个运行时做版本探测：Python 运行时要起
/// `python -c "import importlib.metadata..."` 子进程，体积还要递归 stat 整个
/// venv（数千个文件）。这些结果只有「安装/升级运行时」之后才会变，因此缓存在
/// 进程内存里，避免每次开页都重算一遍。
#[derive(Debug, Clone, Default)]
pub struct RuntimeProbe {
    /// 已安装版本号；未安装或探测失败为空串。
    pub version: String,
    /// 运行时体积（字节）；未安装为 0。
    pub size_bytes: u64,
    /// Python 运行时的 venv 解释器版本（形如 "3.11"），非 Python 运行时为空串。
    pub python_version: String,
}

/// 探测缓存。键为运行时 id —— 进程内数据目录唯一（AppState 启动时解析一次），
/// 所以同一个 id 只可能对应一份运行时。
static RUNTIME_PROBE_CACHE: std::sync::OnceLock<Mutex<HashMap<String, RuntimeProbe>>> =
    std::sync::OnceLock::new();

fn probe_cache() -> &'static Mutex<HashMap<String, RuntimeProbe>> {
    RUNTIME_PROBE_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 失效运行时探测缓存。
///
/// 失效条件：安装 / 升级运行时（含 venv 重建）前后调用一次，因为此时版本号与
/// venv 体积都可能已经变了。除此之外不需要别的失效点——缓存只存在于进程内，
/// 应用重启自然清空；用户手动 pip 升级属于外部行为，由 `ensure_*` 的实时比对兜底。
pub fn invalidate_runtime_probe(id: &str) {
    if let Ok(mut cache) = probe_cache().lock() {
        cache.remove(id);
    }
}

/// 从 KV 读取配置；字段缺省由 serde default 兜底，兼容旧版本。
pub fn load_runtime_config(conn: &rusqlite::Connection) -> RuntimeConfig {
    crate::infra::db::kv_get(conn, RUNTIME_CONFIG_KEY)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<RuntimeConfig>(&raw).ok())
        .unwrap_or_default()
}

/// pip 安装参数：默认 auto 同时给官方与清华源，国内外都可用。
fn pip_index_args(config: &RuntimeConfig) -> Vec<String> {
    match config.pip_index.as_str() {
        "official" => vec!["--index-url".into(), "https://pypi.org/simple".into()],
        "tsinghua" => vec![
            "--index-url".into(),
            "https://pypi.tuna.tsinghua.edu.cn/simple".into(),
        ],
        "aliyun" => vec![
            "--index-url".into(),
            "https://mirrors.aliyun.com/pypi/simple/".into(),
        ],
        "custom" if !config.pip_custom.trim().is_empty() => {
            vec!["--index-url".into(), config.pip_custom.trim().to_string()]
        }
        // auto：官方优先，清华兜底；任一可达即可安装。
        _ => vec![
            "--index-url".into(),
            "https://pypi.org/simple".into(),
            "--extra-index-url".into(),
            "https://pypi.tuna.tsinghua.edu.cn/simple".into(),
        ],
    }
}

/// 判断「版本锁定」输入框里填的是不是 pip 直接引用（URL / VCS），
/// 而不是普通的 PyPI 版本号。普通数字版本要拼成 `mlx-lm==x.y.z`；
/// 直接引用必须原样传给 pip，否则会拼出非法 spec。
fn is_pip_direct_reference(value: &str) -> bool {
    let v = value.trim();
    let lower = v.to_ascii_lowercase();
    // git+https:// / git+ssh:// / https://github.com/... / mlx-lm @ git+...
    lower.starts_with("git+")
        || lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.contains(" @ git+")
        || lower.contains(" @ https://")
}

/// GitHub 直链 + 可选代理兜底（ghproxy / gh-proxy 等前缀）。
fn github_download_urls(url: &str, proxy: &str) -> Vec<String> {
    let mut urls = vec![url.to_string()];
    let prefix = proxy.trim().trim_end_matches('/');
    if !prefix.is_empty() && url.starts_with("https://github.com/") {
        urls.push(format!("{}/{}", prefix, url.trim_start_matches("https://")));
    }
    urls
}

fn http_client() -> AppResult<reqwest::Client> {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(RUNTIME_PROBE_TIMEOUT_SECS))
        .timeout(std::time::Duration::from_secs(180))
        .user_agent(crate::constants::USER_AGENT)
        .build()
        .map_err(|e| AppError::Http(format!("HTTP 客户端初始化失败: {e}")))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogModel {
    pub id: String,
    pub name: String,
    pub repo: String,
    pub file: String,
    pub size_gb: f64,
    pub quant: String,
    pub params_b: f64,
    pub description: String,
    pub tier_gb: f64,
    pub expected_sha256: Option<String>,
}

pub fn catalog() -> Vec<CatalogModel> {
    vec![
        CatalogModel {
            id: "qwen2.5-1.5b-q4".into(),
            name: "Qwen2.5 1.5B Instruct".into(),
            repo: "bartowski/Qwen2.5-1.5B-Instruct-GGUF".into(),
            file: "Qwen2.5-1.5B-Instruct-Q4_K_M.gguf".into(),
            size_gb: 0.99,
            quant: "Q4_K_M".into(),
            params_b: 1.5,
            description: "轻量快速，适合 8GB 内存机器日常问答".into(),
            tier_gb: 1.0,
            expected_sha256: None,
        },
        CatalogModel {
            id: "qwen2.5-7b-q4".into(),
            name: "Qwen2.5 7B Instruct".into(),
            repo: "bartowski/Qwen2.5-7B-Instruct-GGUF".into(),
            file: "Qwen2.5-7B-Instruct-Q4_K_M.gguf".into(),
            size_gb: 4.68,
            quant: "Q4_K_M".into(),
            params_b: 7.0,
            description: "综合体验与体积的最佳平衡，推荐首选".into(),
            tier_gb: 4.7,
            expected_sha256: None,
        },
        CatalogModel {
            id: "llama3.1-8b-q4".into(),
            name: "Llama 3.1 8B Instruct".into(),
            repo: "bartowski/Meta-Llama-3.1-8B-Instruct-GGUF".into(),
            file: "Meta-Llama-3.1-8B-Instruct-Q4_K_M.gguf".into(),
            size_gb: 4.92,
            quant: "Q4_K_M".into(),
            params_b: 8.0,
            description: "英文写作与通用任务表现稳定".into(),
            tier_gb: 4.7,
            expected_sha256: None,
        },
        CatalogModel {
            id: "qwen2.5-14b-q4".into(),
            name: "Qwen2.5 14B Instruct".into(),
            repo: "bartowski/Qwen2.5-14B-Instruct-GGUF".into(),
            file: "Qwen2.5-14B-Instruct-Q4_K_M.gguf".into(),
            size_gb: 8.99,
            quant: "Q4_K_M".into(),
            params_b: 14.0,
            description: "更强的推理与长文能力，适合 24GB+ 内存".into(),
            tier_gb: 8.5,
            expected_sha256: None,
        },
        CatalogModel {
            id: "qwen2.5-32b-q4".into(),
            name: "Qwen2.5 32B Instruct".into(),
            repo: "bartowski/Qwen2.5-32B-Instruct-GGUF".into(),
            file: "Qwen2.5-32B-Instruct-Q4_K_M.gguf".into(),
            size_gb: 19.85,
            quant: "Q4_K_M".into(),
            params_b: 32.0,
            description: "本地旗舰体验，需要 48GB 以上统一内存".into(),
            tier_gb: 14.5,
            expected_sha256: None,
        },
    ]
}

pub fn recommend(profile: &HardwareProfile) -> CatalogModel {
    let usable_gb = profile.usable_memory_bytes as f64 / 1024.0 / 1024.0 / 1024.0;
    let mut choice = catalog()[0].clone();
    for item in catalog() {
        if item.size_gb * 1.3 <= usable_gb * 0.9 {
            choice = item;
        }
    }
    choice
}

use std::sync::OnceLock;

/// 应用内置资源根目录（由 AppState 初始化时设置）。
/// dev 模式 = src-tauri/，打包模式 = Contents/Resources/。
static RESOURCE_DIR: OnceLock<PathBuf> = OnceLock::new();

pub fn set_resource_dir(path: PathBuf) {
    let _ = RESOURCE_DIR.set(path);
}

fn resource_dir() -> Option<&'static Path> {
    RESOURCE_DIR.get().map(|p| p.as_path())
}

/// 生成内置运行时的候选路径。Tauri 在 macOS 上会把 `bundle.resources` 的
/// `resources/engine` 原样放到 `Contents/Resources/resources/engine`，
/// 因此 release 与 dev 的层级不同，这里统一列出，避免漏掉任一种布局。
fn bundled_candidates(root: Option<&Path>, exe_dir: Option<&Path>, subdir: &str, name: &str) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(root) = root {
        // dev: resource_dir = src-tauri/
        candidates.push(root.join("resources/engine").join(subdir).join(name));
        // 若 Tauri 未来改写成扁平布局，也兼容。
        candidates.push(root.join("engine").join(subdir).join(name));
    }
    if let Some(exe_dir) = exe_dir {
        // dev 模式：Tauri 把 bundle.resources 复制到 target/<profile>/resources/engine/，
        // 而 resource_dir() 在 dev 下可能返回 Err（set_resource_dir 未被调用）。
        // 缺这条候选时 dev 会误报「未找到 llama-server」，必须每次打包才能测。
        candidates.push(exe_dir.join("resources/engine").join(subdir).join(name));
        candidates.push(exe_dir.join("engine").join(subdir).join(name));
        candidates.push(exe_dir.join("../Resources/engine").join(subdir).join(name));
        // 实际 release 布局：Contents/Resources/resources/engine/
        candidates.push(exe_dir.join("../Resources/resources/engine").join(subdir).join(name));
    }
    candidates
}

/// 解析可执行文件：环境变量 → 应用内置资源 → 应用数据目录 → Homebrew → PATH。
///
/// 内置资源目录（打包后由 bundle.resources 放入）：
/// - macOS: ForU.app/Contents/Resources/resources/engine/llama/
/// - 开发模式: 项目 src-tauri/resources/engine/llama/
/// llama-server 用 @rpath 依赖同目录的 dylib，因此必须整体打包、就地运行。
pub fn resolve_binary(names: &[&str], data_dir: &Path) -> Option<PathBuf> {
    for name in names {
        let env_key = format!("LOCAL_LLM_{}", name.to_ascii_uppercase().replace(['-', '.'], "_"));
        if let Ok(value) = std::env::var(&env_key) {
            let path = PathBuf::from(value);
            if path.exists() {
                return Some(path);
            }
        }
        let mut candidates = Vec::new();

        // llama-server 的 @rpath dylib 必须与其同目录，故放入 engine/llama/ 子目录。
        let bundled_subdir = if name.contains("llama") {
            "llama"
        } else if name.contains("mistral") {
            "mistralrs"
        } else {
            "mlx"
        };
        candidates.extend(bundled_candidates(resource_dir(), None, bundled_subdir, name));
        // 兜底：可执行文件同目录及其 Resources/（release 与 dev target 目录均适用）。
        // macOS 上 current_exe() 返回的是启动路径；若通过 ~/.local/bin/foru 软链
        // 启动，资源实际在真实二进制旁边，因此软链目录与 canonical 目录都要找。
        for exe_dir in current_exe_dirs() {
            candidates.extend(bundled_candidates(None, Some(&exe_dir), bundled_subdir, name));
        }
        // 原有候选：应用数据目录（用户自装 / MLX 自动安装）→ 系统路径。
        candidates.push(data_dir.join("runtime").join(name));
        candidates.push(PathBuf::from("/opt/homebrew/bin").join(name));
        candidates.push(PathBuf::from("/usr/local/bin").join(name));
        if let Some(home) = dirs::home_dir() {
            candidates.push(home.join(".local/bin").join(name));
        }
        for candidate in candidates {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        if let Some(path) = which(name) {
            return Some(path);
        }
    }
    None
}

fn which(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// 当前可执行文件所在目录列表：原始启动目录 + 解析软链后的真实目录。
/// macOS `current_exe()` 不会解析软链；`~/.local/bin/foru` 这种安装方式会让
/// 资源查找落在 `~/.local/bin` 而漏掉真实二进制旁的 `resources/engine`。
fn current_exe_dirs() -> Vec<PathBuf> {
    match std::env::current_exe() {
        Ok(exe) => exe_dirs_for(&exe),
        Err(_) => Vec::new(),
    }
}

fn exe_dirs_for(exe: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(parent) = exe.parent() {
        dirs.push(parent.to_path_buf());
    }
    if let Ok(canonical) = std::fs::canonicalize(exe) {
        if let Some(parent) = canonical.parent() {
            let real = parent.to_path_buf();
            if !dirs.contains(&real) {
                dirs.push(real);
            }
        }
    }
    dirs
}

pub fn llama_server_binary(data_dir: &Path) -> Option<PathBuf> {
    let found = resolve_binary(&["llama-server"], data_dir);
    log::info!(
        "llama-server 查找: resource_dir={:?}, 结果={:?}",
        resource_dir(),
        found
    );
    found
}

pub fn mlx_server_binary(data_dir: &Path) -> Option<PathBuf> {
    resolve_binary(&["mlx_lm.server"], data_dir).or_else(|| {
        // 自动安装后的 venv 内路径（symlink 可能未建或失效时的兜底）。
        let venv = data_dir.join("runtime/mlx-venv/bin/mlx_lm.server");
        if venv.is_file() {
            return Some(venv);
        }
        // 开发环境的本地 venv 兜底（uv / pip 安装的 mlx-lm）。
        let cwd = std::env::current_dir().ok()?;
        for candidate in [
            cwd.join(".venv-mlx/bin/mlx_lm.server"),
            cwd.join(".venv/bin/mlx_lm.server"),
        ] {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        None
    })
}

/// 读取解释器的 (major, minor)。用于判断既有 venv 是否满足新包要求。
fn python_version(program: &Path) -> Option<(u32, u32)> {
    let output = std::process::Command::new(program)
        .args(["-c", "import sys; print(sys.version_info[0], sys.version_info[1])"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut parts = text.split_whitespace();
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// 候选解释器：版本化优先，其次 PATH / Homebrew 的 python3，最后系统 python3。
/// 同一路径只保留一次。
fn python_candidates() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut push = |p: PathBuf| {
        if p.is_file() && !out.contains(&p) {
            out.push(p);
        }
    };
    for name in ["python3.13", "python3.12", "python3.11", "python3.10", "python3"] {
        if let Some(p) = which(name) {
            push(p);
        }
        for base in ["/opt/homebrew/bin", "/usr/local/bin"] {
            push(PathBuf::from(base).join(name));
        }
    }
    push(PathBuf::from("/opt/homebrew/bin/python3"));
    push(PathBuf::from("/usr/local/bin/python3"));
    push(PathBuf::from("/usr/bin/python3"));
    out
}

/// 找一个可用且带 venv、且版本不低于 min 的 Python 解释器。
/// 旧逻辑只看 `-m venv --help`，会把 macOS 自带的 Python 3.9 当成可用解释器，
/// 导致 mlx-lm 0.30+（要求 >=3.11）永远装不上。
fn python_with_venv_min(min: (u32, u32)) -> Option<PathBuf> {
    python_candidates().into_iter().find(|p| {
        if !python_version(p).map(|v| v >= min).unwrap_or(false) {
            return false;
        }
        std::process::Command::new(p)
            .args(["-m", "venv", "--help"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    })
}

/// 取子进程输出末尾几行作为错误详情；pip 的 "No matching distribution"
/// 等关键信息通常就在最后两行，此前用 `.status()` 把它们全丢了。
fn output_tail(output: &std::process::Output) -> String {
    let bytes = if output.stderr.is_empty() {
        &output.stdout
    } else {
        &output.stderr
    };
    let lines: Vec<String> = String::from_utf8_lossy(bytes)
        .lines()
        .map(|line| line.trim().chars().take(240).collect())
        .filter(|line: &String| !line.is_empty())
        .collect();
    let start = lines.len().saturating_sub(12);
    lines[start..].join("\n")
}

/// venv 内的 Python 解释器路径（跨平台）。
fn venv_python(venv_dir: &Path) -> PathBuf {
    if cfg!(windows) {
        venv_dir.join("Scripts/python.exe")
    } else {
        venv_dir.join("bin/python")
    }
}

/// 确保 venv 里能通过 `python -m pip` 调用 pip。
///
/// uv 创建的 venv 默认没有 pip（既没有 `bin/pip`，也没有 pip 模块），
/// 直接执行 `bin/pip` 会得到 "No such file or directory (os error 2)"。
/// 这里统一走 `python -m pip`，缺失时用标准库 ensurepip 引导。
/// 同步调用，必须在 spawn_blocking 里执行。
fn ensure_pip(python: &Path, label: &str) -> AppResult<()> {
    let pip_ready = || {
        std::process::Command::new(python)
            .args(["-m", "pip", "--version"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    };
    if pip_ready() {
        return Ok(());
    }
    log::info!("{label} venv 缺少 pip，尝试 ensurepip 引导: {:?}", python);
    let output = std::process::Command::new(python)
        .args(["-m", "ensurepip", "--upgrade"])
        .output()
        .map_err(|e| AppError::Engine(format!("引导 pip 失败: {e}")))?;
    if !output.status.success() || !pip_ready() {
        let detail = output_tail(&output);
        return Err(AppError::Engine(format!(
            "{label} venv 缺少可用的 pip，ensurepip 引导也失败：\n{}",
            if detail.is_empty() {
                "请安装带 ensurepip 的 Python 后重试".to_string()
            } else {
                detail
            }
        )));
    }
    Ok(())
}

/// 确保 venv 存在且 Python 版本满足要求；不满足时重建（保留同一路径，
/// 所以 runtime 根目录下的 mlx_lm.server symlink 无需改动）。
fn ensure_venv(
    data_dir: &Path,
    venv_dir: &Path,
    min: (u32, u32),
    label: &str,
) -> AppResult<PathBuf> {
    let python = venv_python(venv_dir);
    if venv_dir.is_dir() {
        let compatible = python_version(&python).map(|v| v >= min).unwrap_or(false);
        if compatible {
            ensure_pip(&python, label)?;
            return Ok(python);
        }
        match python_version(&python) {
            Some((major, minor)) => log::info!(
                "{label} 现有 venv 使用 Python {major}.{minor}，低于要求的 {}.{}，将重建 venv",
                min.0,
                min.1
            ),
            None => log::warn!("{label} 现有 venv 缺少可用 Python，将重建 venv"),
        }
        std::fs::remove_dir_all(venv_dir)
            .map_err(|e| AppError::Engine(format!("清理旧 {label} venv 失败: {e}")))?;
    }
    let base = python_with_venv_min(min).ok_or_else(|| {
        AppError::Engine(format!(
            "自动安装 {label} 需要 Python {}.{} 或更新版本（含 venv）。请先安装较新的 Python",
            min.0, min.1
        ))
    })?;
    std::fs::create_dir_all(data_dir.join("runtime"))
        .map_err(|e| AppError::Engine(format!("创建运行时目录失败: {e}")))?;
    let output = std::process::Command::new(&base)
        .args(["-m", "venv"])
        .arg(venv_dir)
        .output()
        .map_err(|e| AppError::Engine(format!("创建 Python venv 失败: {e}")))?;
    if !output.status.success() {
        return Err(AppError::Engine(format!(
            "创建 Python venv 失败：\n{}",
            output_tail(&output)
        )));
    }
    ensure_pip(&python, label)?;
    Ok(python)
}

/// MLX runtime 安装/升级。version 为空表示跟最新版；force=true 时强制 --upgrade。
/// pip 源由运行时中心配置决定（auto 时官方 + 清华双源）。
///
/// pip 安装要跑 1~3 分钟，是典型的阻塞重活：venv 准备阶段（建目录、起 python
/// 子进程校验版本、必要时重建 venv）整体放进 `spawn_blocking`，pip 本身改用
/// `tokio::process` 以便 await（可被取消），两种情况都不会再冻结 tokio worker。
pub async fn install_mlx(data_dir: &Path, version: Option<&str>, force: bool) -> AppResult<PathBuf> {
    let pip_args = runtime_config()
        .read()
        .map(|c| pip_index_args(&c))
        .unwrap_or_else(|_| pip_index_args(&RuntimeConfig::default()));

    let runtime_dir = data_dir.join("runtime");
    let venv_dir = runtime_dir.join("mlx-venv");
    let server = venv_dir.join("bin/mlx_lm.server");

    // 准备阶段全是同步重活，放阻塞线程池执行，避免占住 tokio worker 线程。
    let prepared = tokio::task::spawn_blocking({
        let data_dir = data_dir.to_path_buf();
        let runtime_dir = runtime_dir.clone();
        let venv_dir = venv_dir.clone();
        move || -> AppResult<Option<PathBuf>> {
            std::fs::create_dir_all(&runtime_dir)
                .map_err(|e| AppError::Engine(format!("创建运行时目录失败: {e}")))?;
            if !force {
                if let Some(path) = mlx_server_binary(&data_dir) {
                    return Ok(Some(path));
                }
            }
            // 接下来可能要重建 venv，缓存里的版本与体积随即失效。
            invalidate_runtime_probe("mlx");
            // mlx-lm 0.30+ 要求 Python >= 3.11；旧的 3.9 venv 会让 pip 找不到候选版本。
            ensure_venv(&data_dir, &venv_dir, (3, 11), "MLX")?;
            Ok(None)
        }
    })
    .await
    .map_err(|e| AppError::Engine(format!("准备 MLX venv 任务失败: {e}")))??;

    if let Some(path) = prepared {
        return Ok(path);
    }

    let spec = match version.map(str::trim).filter(|v| !v.is_empty()) {
        // 允许在「版本锁定」里直接填 GitHub 分支/仓库，用于安装尚未发版的新架构支持
        // （如 mlx-lm 上游 PR 中的 minicpm5_moe）。这类地址必须原样交给 pip，
        // 不能拼成 `mlx-lm==<地址>`。accept 三种写法：
        //   git+https://github.com/...          完整 pip VCS URL
        //   https://github.com/...@branch       pip 也能识别的 https VCS 简写
        //   mlx-lm @ git+https://...            PEP 508 direct reference
        Some(v) if is_pip_direct_reference(v) => v.to_string(),
        Some(v) => format!("mlx-lm=={v}"),
        None => "mlx-lm".to_string(),
    };
    // uv 创建的 venv 没有 bin/pip，统一用 `python -m pip`（ensure_venv 已引导 pip）。
    let python = venv_python(&venv_dir);
    let mut args: Vec<&str> = vec!["-m", "pip", "install", "--disable-pip-version-check"];
    if force {
        args.push("--upgrade");
    }
    args.extend(pip_args.iter().map(String::as_str));
    args.push(&spec);
    log::info!("安装/升级 mlx-lm: {:?}", args);
    let output = tokio::process::Command::new(&python)
        .args(&args)
        .output()
        .await
        .map_err(|e| AppError::Engine(format!("安装 mlx-lm 失败: {e}")))?;
    // pip 装完（哪怕是装到一半失败）后版本与体积都可能变了，缓存必须失效。
    invalidate_runtime_probe("mlx");
    if !output.status.success() || !server.is_file() {
        let detail = output_tail(&output);
        let hint = if detail.contains("No matching distribution")
            || detail.contains("Could not find a version")
        {
            "（通常是当前 venv 的 Python 版本过低，或 pip 源里没有该版本）"
        } else {
            ""
        };
        return Err(AppError::Engine(format!(
            "安装 mlx-lm 失败{hint}：\n{}",
            if detail.is_empty() {
                "安装完成后未找到 mlx_lm.server".to_string()
            } else {
                detail
            }
        )));
    }

    let link = runtime_dir.join("mlx_lm.server");
    #[cfg(unix)]
    if !link.exists() {
        let _ = std::os::unix::fs::symlink(&server, &link);
    }
    log::info!("MLX runtime 安装完成: {:?}", server);
    Ok(server)
}

/// 确保 MLX runtime 可用：缺失时自动安装；若运行时中心锁定了版本且不一致，则升级。
/// pip 源与版本都取自运行时中心配置。
pub async fn ensure_mlx_runtime(data_dir: &Path) -> AppResult<PathBuf> {
    let version = runtime_config()
        .read()
        .ok()
        .map(|c| c.mlx_version.trim().to_string())
        .unwrap_or_default();
    let installed = mlx_server_binary(data_dir);
    if let Some(path) = installed {
        // 版本比对必须用实时值：缓存可能落后于用户在应用外手动 pip 升级的结果。
        if version.is_empty() || runtime_version_live("mlx", data_dir).await == version {
            return Ok(path);
        }
        log::info!("MLX 已安装版本与运行时中心锁定版本不一致，开始升级到 {version}");
        return install_mlx(data_dir, Some(&version), true).await;
    }
    install_mlx(data_dir, Some(&version), false).await
}

/// 自带 venv 里的 mlx_vlm.server（不经 PATH 查找，保证版本可控）。
pub fn venv_mlx_vlm_server(data_dir: &Path) -> PathBuf {
    let venv = data_dir.join("runtime/mlx-venv");
    if cfg!(windows) {
        venv.join("Scripts/mlx_vlm.server.exe")
    } else {
        venv.join("bin/mlx_vlm.server")
    }
}

/// 读取自带 venv 内已安装的 mlx-vlm 版本；读不到返回空串。
///
/// 必须用实时值：用户在应用外手动 pip 升级过、或应用启动前缓存了旧版本，
/// 都会让「只判断二进制是否存在」的旧逻辑跳过升级，导致新架构加载失败。
async fn mlx_vlm_installed_version(data_dir: &Path) -> String {
    let python = venv_python(&data_dir.join("runtime/mlx-venv"));
    if !python.is_file() {
        return String::new();
    }
    tokio::task::spawn_blocking(move || {
        run_version(
            &python,
            &[
                "-c",
                "import importlib.metadata as m; print(m.version('mlx-vlm'))",
            ],
        )
    })
    .await
    .unwrap_or_default()
}

/// 版本比较：installed 是否 >= required。按数字段逐段比较，忽略后缀（rc1 等）。
fn version_at_least(installed: &str, required: &str) -> bool {
    let parse = |value: &str| -> Vec<u64> {
        value
            .split(|c: char| !c.is_ascii_digit())
            .filter(|part| !part.is_empty())
            .filter_map(|part| part.parse::<u64>().ok())
            .collect()
    };
    let installed = parse(installed);
    let required = parse(required);
    for index in 0..installed.len().max(required.len()) {
        let left = installed.get(index).copied().unwrap_or(0);
        let right = required.get(index).copied().unwrap_or(0);
        if left != right {
            return left > right;
        }
    }
    true
}

/// 安装/升级 mlx-vlm 到自带 venv。version 为空表示跟最新版。
///
/// 与 mlx-lm 共用同一个 venv：pip 装 mlx-vlm 时若拉高了 mlx-lm 的下限，
/// 会顺带升级 mlx-lm，两个后端始终在同一套依赖里。
pub async fn install_mlx_vlm(data_dir: &Path, version: &str, force: bool) -> AppResult<PathBuf> {
    let pip_args = runtime_config()
        .read()
        .map(|c| pip_index_args(&c))
        .unwrap_or_else(|_| pip_index_args(&RuntimeConfig::default()));
    let runtime_dir = data_dir.join("runtime");
    let venv_dir = runtime_dir.join("mlx-venv");
    let server = venv_dir.join("bin/mlx_vlm.server");
    // 视觉模型可能先于文本模型加载：这里直接准备 venv + pip，不再要求
    // 「先加载一次文本模型」。ensure_venv 对已兼容的 venv 只是快速校验。
    let data_dir_owned = data_dir.to_path_buf();
    let venv_dir_owned = venv_dir.clone();
    let python = tokio::task::spawn_blocking(move || {
        ensure_venv(&data_dir_owned, &venv_dir_owned, (3, 11), "MLX")
    })
    .await
    .map_err(|e| AppError::Engine(format!("准备 MLX venv 任务失败: {e}")))??;
    let spec = match version.trim() {
        // 允许在「版本锁定」里直接填 GitHub 分支/仓库，用于安装尚未发版的架构支持。
        // 这类地址必须原样交给 pip，不能拼成 `mlx-vlm==<地址>`。
        v if is_pip_direct_reference(v) => v.to_string(),
        v if v.is_empty() => "mlx-vlm".to_string(),
        v => format!("mlx-vlm=={v}"),
    };
    let mut args: Vec<&str> = vec!["-m", "pip", "install", "--disable-pip-version-check"];
    if force {
        args.push("--upgrade");
    }
    args.extend(pip_args.iter().map(String::as_str));
    args.push(&spec);
    log::info!("安装/升级 mlx-vlm: {:?}", args);
    let output = tokio::process::Command::new(&python)
        .args(&args)
        .output()
        .await
        .map_err(|e| AppError::Engine(format!("安装 mlx-vlm 失败: {e}")))?;
    // pip 装完（哪怕是装到一半失败）后版本与体积都可能变了，缓存必须失效。
    // mlx-vlm 与 mlx-lm 共用同一个 venv：pip 可能顺带动了 mlx-lm，两个都要清。
    invalidate_runtime_probe("mlx-vlm");
    invalidate_runtime_probe("mlx");
    if !output.status.success() || !server.is_file() {
        let detail = output_tail(&output);
        let detail = if detail.is_empty() {
            "安装完成但未找到 mlx_vlm.server".to_string()
        } else {
            detail
        };
        let hint = if detail.contains("No matching distribution")
            || detail.contains("Could not find a version")
        {
            "（通常是当前 venv 的 Python 版本过低，或 pip 源里没有该版本）"
        } else {
            ""
        };
        return Err(AppError::Engine(format!(
            "安装 mlx-vlm {version} 失败{hint}：\n{detail}\n\n\
             提示：mlx-vlm 需要 {version} 及以上（MiniCPM5 等新架构只在该版本之后才有实现）。\
             请检查「运行时中心」的 pip 源设置与网络连通性后重试。"
        )));
    }
    let link = runtime_dir.join("mlx_vlm.server");
    #[cfg(unix)]
    if !link.exists() {
        let _ = std::os::unix::fs::symlink(&server, &link);
    }
    Ok(server)
}

/// 确保 mlx-vlm 运行时可用：缺失时安装，版本低于要求时升级。
///
/// 版本下限是硬要求（`MLX_VLM_VERSION`）：MiniCPM5 MoE 这类新架构的实现
/// 只在 mlx-vlm 0.8.4+ 里，旧版本即使能启动服务也会在加载权重时找不到
/// `mlx_vlm.models.minicpm5_moe` 而失败。运行时中心里锁定的版本只在不低于
/// 该下限时才生效（GitHub 分支地址则原样交给 pip）。
pub async fn ensure_mlx_vlm_runtime(data_dir: &Path) -> AppResult<PathBuf> {
    let pinned = runtime_config()
        .read()
        .ok()
        .map(|c| c.mlx_vlm_version.trim().to_string())
        .unwrap_or_default();
    let required = resolve_required_mlx_vlm_version(&pinned);
    let installed = mlx_vlm_installed_version(data_dir).await;
    let venv_server = venv_mlx_vlm_server(data_dir);
    if !installed.is_empty() && version_at_least(&installed, &required) && venv_server.is_file() {
        return Ok(venv_server);
    }
    if !installed.is_empty() {
        log::info!("mlx-vlm 已安装 {installed}，低于所需 {required}，开始升级");
    }
    install_mlx_vlm(data_dir, &required, !installed.is_empty()).await
}

/// 实际要求的 mlx-vlm 版本：用户锁定版本与硬下限取更高者。
///
/// 锁定值可以是 GitHub 分支地址（pip direct reference），此时不做版本比较，
/// 原样透传给 pip——上游尚未发版的新架构支持只能这样装。
fn resolve_required_mlx_vlm_version(pinned: &str) -> String {
    let pinned = pinned.trim();
    if pinned.is_empty() {
        return MLX_VLM_VERSION.to_string();
    }
    if is_pip_direct_reference(pinned) {
        return pinned.to_string();
    }
    if version_at_least(pinned, MLX_VLM_VERSION) {
        pinned.to_string()
    } else {
        MLX_VLM_VERSION.to_string()
    }
}

pub fn mistralrs_binary(data_dir: &Path) -> Option<PathBuf> {
    resolve_binary(&["mistralrs", "mistralrs-server"], data_dir).or_else(|| {
        let local = data_dir.join("runtime/mistralrs/mistralrs");
        local.is_file().then_some(local)
    })
}

/// 根据平台选择 mistral.rs 官方 release 二进制包。
fn mistralrs_asset() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Some("mistralrs-metal-aarch64-apple-darwin.tar.gz"),
        ("macos", "x86_64") => Some("mistralrs-metal-x86_64-apple-darwin.tar.gz"),
        ("linux", "x86_64") => Some("mistralrs-cpu-x86_64-unknown-linux-gnu.tar.gz"),
        ("linux", "aarch64") => Some("mistralrs-cpu-aarch64-unknown-linux-gnu.tar.gz"),
        _ => None,
    }
}

/// 安装/升级 mistral.rs：从 GitHub Release 拉预编译包，直连失败可走代理镜像。
/// version 形如 `v0.9.5`；留空使用默认固定版本。
pub async fn install_mistralrs(
    data_dir: &Path,
    version: Option<&str>,
    force: bool,
) -> AppResult<PathBuf> {
    let asset = mistralrs_asset().ok_or_else(|| {
        AppError::Engine(
            "当前平台暂无 mistral.rs 预编译包，请按 https://mistral.rs 的指引手动安装".into(),
        )
    })?;
    let tag = version
        .map(|v| v.trim())
        .filter(|v| !v.is_empty())
        .unwrap_or(MISTRALRS_VERSION);
    let url = format!(
        "https://github.com/EricLBuehler/mistral.rs/releases/download/{tag}/{asset}"
    );
    let proxy = runtime_config()
        .read()
        .ok()
        .map(|c| c.github_proxy.clone())
        .unwrap_or_default();
    let urls = github_download_urls(&url, &proxy);

    let install_dir = data_dir.join("runtime").join("mistralrs");
    let binary = install_dir.join("mistralrs");
    let archive = install_dir.join(asset);
    if binary.is_file() && !force {
        return Ok(binary);
    }
    std::fs::create_dir_all(&install_dir)
        .map_err(|e| AppError::Engine(format!("创建 mistral.rs 运行时目录失败: {e}")))?;

    let client = http_client()?;
    let mut last_error = String::new();
    let mut bytes = None;
    for candidate in &urls {
        log::info!("下载 mistral.rs: {candidate}");
        match client.get(candidate).send().await {
            Ok(resp) if resp.status().is_success() => match resp.bytes().await {
                Ok(data) => {
                    bytes = Some(data);
                    break;
                }
                Err(e) => last_error = format!("读取安装包失败: {e}"),
            },
            Ok(resp) => last_error = format!("HTTP {}", resp.status()),
            Err(e) => last_error = e.to_string(),
        }
    }
    let bytes = bytes.ok_or_else(|| {
        AppError::Engine(format!(
            "下载 mistral.rs 失败（直连{}代理均不可用）: {last_error}。可在运行时中心配置 GitHub 代理后重试",
            if urls.len() > 1 { "与" } else { "" }
        ))
    })?;
    std::fs::write(&archive, &bytes)
        .map_err(|e| AppError::Engine(format!("写入 mistral.rs 安装包失败: {e}")))?;

    // 解压是同步子进程，放阻塞线程池，避免占住 tokio worker 线程。
    let status = tokio::task::spawn_blocking({
        let archive = archive.clone();
        let install_dir = install_dir.clone();
        move || {
            std::process::Command::new("tar")
                .arg("-xzf")
                .arg(&archive)
                .current_dir(&install_dir)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .status()
        }
    })
    .await
    .map_err(|e| AppError::Engine(format!("解压 mistral.rs 任务失败: {e}")))?
    .map_err(|e| AppError::Engine(format!("解压 mistral.rs 失败: {e}")))?;
    // 解压后二进制版本与体积都变了，缓存必须失效。
    invalidate_runtime_probe("mistralrs");
    if !status.success() {
        return Err(AppError::Engine(
            "解压 mistral.rs 失败，请检查下载是否完整后重试".into(),
        ));
    }
    if !binary.is_file() {
        return Err(AppError::Engine(
            "mistral.rs 安装包中未找到 mistralrs 可执行文件".into(),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755));
    }
    let _ = std::fs::remove_file(&archive);
    log::info!("mistral.rs 安装完成: {:?}", binary);
    Ok(binary)
}

/// 确保 mistral.rs 可用：缺失时按运行时中心配置自动安装。
pub async fn ensure_mistralrs_runtime(data_dir: &Path) -> AppResult<PathBuf> {
    if let Some(path) = mistralrs_binary(data_dir) {
        return Ok(path);
    }
    let version = runtime_config()
        .read()
        .ok()
        .map(|c| c.mistralrs_version.clone())
        .unwrap_or_default();
    install_mistralrs(data_dir, Some(&version), false).await
}

const ONNX_BRIDGE_PY: &str = include_str!("../../resources/engine/onnx/onnx_bridge.py");

/// 安装/升级 ONNX Runtime GenAI 并写入 OpenAI 兼容桥接脚本。
///
/// 与 MLX 同样处理：venv 准备阶段放 `spawn_blocking`，pip 装包用
/// `tokio::process` await，长安装不会冻结 tokio worker。
pub async fn install_onnx(
    data_dir: &Path,
    version: Option<&str>,
    force: bool,
) -> AppResult<(PathBuf, PathBuf)> {
    let pip_args = runtime_config()
        .read()
        .map(|c| pip_index_args(&c))
        .unwrap_or_else(|_| pip_index_args(&RuntimeConfig::default()));

    let venv = data_dir.join("runtime/onnx-venv");
    let python = if cfg!(windows) {
        venv.join("Scripts/python.exe")
    } else {
        venv.join("bin/python")
    };
    let bridge = data_dir.join("runtime/onnx_bridge.py");

    // venv 校验/重建是同步重活，放阻塞线程池执行。
    tokio::task::spawn_blocking({
        let data_dir = data_dir.to_path_buf();
        let venv = venv.clone();
        move || -> AppResult<()> {
            // 即将校验/重建 venv，缓存里的版本与体积随即失效。
            invalidate_runtime_probe("onnx");
            // 已存在但 Python 过旧的 venv 会导致 pip 找不到匹配 wheel，这里统一校验。
            ensure_venv(&data_dir, &venv, (3, 10), "ONNX Runtime GenAI")?;
            Ok(())
        }
    })
    .await
    .map_err(|e| AppError::Engine(format!("准备 ONNX venv 任务失败: {e}")))??;

    let spec = match version {
        Some(v) if !v.trim().is_empty() => format!("onnxruntime-genai=={}", v.trim()),
        _ => format!("onnxruntime-genai=={ONNX_GENAI_VERSION}"),
    };
    if force || !python.is_file() {
        let mut args: Vec<&str> = vec!["-m", "pip", "install", "--disable-pip-version-check"];
        if force {
            args.push("--upgrade");
        }
        args.extend(pip_args.iter().map(String::as_str));
        args.push(&spec);
        log::info!("安装/升级 onnxruntime-genai: {:?}", args);
        let output = tokio::process::Command::new(&python)
            .args(&args)
            .output()
            .await
            .map_err(|e| AppError::Engine(format!("安装 onnxruntime-genai 失败: {e}")))?;
        // 装完（哪怕失败）后版本与体积都可能变了，缓存必须失效。
        invalidate_runtime_probe("onnx");
        if !output.status.success() || !python.is_file() {
            let detail = output_tail(&output);
            return Err(AppError::Engine(format!(
                "安装 onnxruntime-genai 失败（请检查 Python 版本或在运行时中心更换 pip 源）：\n{}",
                if detail.is_empty() {
                    "安装完成后未找到 venv Python".to_string()
                } else {
                    detail
                }
            )));
        }
    }

    let bridge_current = std::fs::read_to_string(&bridge)
        .map(|text| text == ONNX_BRIDGE_PY)
        .unwrap_or(false);
    if !bridge_current {
        std::fs::write(&bridge, ONNX_BRIDGE_PY)
            .map_err(|e| AppError::Engine(format!("写入 ONNX 桥接脚本失败: {e}")))?;
    }
    Ok((python, bridge))
}

/// 确保 ONNX Runtime GenAI 可用：缺失时按运行时中心配置自动安装。
pub async fn ensure_onnx_runtime(data_dir: &Path) -> AppResult<(PathBuf, PathBuf)> {
    let venv = data_dir.join("runtime/onnx-venv");
    let python = if cfg!(windows) {
        venv.join("Scripts/python.exe")
    } else {
        venv.join("bin/python")
    };
    let version = runtime_config()
        .read()
        .ok()
        .map(|c| c.onnx_version.clone())
        .unwrap_or_default();
    if python.is_file() {
        let bridge = data_dir.join("runtime/onnx_bridge.py");
        // 应用升级后桥接脚本可能变化，内容不一致时始终重写。
        let current = std::fs::read_to_string(&bridge)
            .map(|text| text == ONNX_BRIDGE_PY)
            .unwrap_or(false);
        if !current {
            std::fs::write(&bridge, ONNX_BRIDGE_PY)
                .map_err(|e| AppError::Engine(format!("写入 ONNX 桥接脚本失败: {e}")))?;
        }
        return Ok((python, bridge));
    }
    install_onnx(data_dir, Some(&version), false).await
}

/// Python 运行时的 venv 解释器版本，供运行时中心展示。
pub fn runtime_python_version(id: &str, data_dir: &Path) -> String {
    let python = match id {
        "mlx" | "mlx-vlm" => venv_python(&data_dir.join("runtime/mlx-venv")),
        "onnx" if cfg!(windows) => data_dir.join("runtime/onnx-venv/Scripts/python.exe"),
        "onnx" => data_dir.join("runtime/onnx-venv/bin/python"),
        _ => return String::new(),
    };
    python_version(&python)
        .map(|(major, minor)| format!("{major}.{minor}"))
        .unwrap_or_default()
}

/// 运行时中心：已安装路径。llama.cpp / Ollama 可能是系统安装或随包内置。
pub fn runtime_path(id: &str, data_dir: &Path) -> Option<PathBuf> {
    match id {
        "llamacpp" => llama_server_binary(data_dir),
        "mlx" => mlx_server_binary(data_dir),
        "mlx-vlm" => {
            let server = venv_mlx_vlm_server(data_dir);
            server.is_file().then_some(server)
        }
        "mistralrs" => mistralrs_binary(data_dir),
        "onnx" => {
            let python = if cfg!(windows) {
                data_dir.join("runtime/onnx-venv/Scripts/python.exe")
            } else {
                data_dir.join("runtime/onnx-venv/bin/python")
            };
            python.is_file().then_some(python)
        }
        "ollama" => resolve_binary(&["ollama"], data_dir),
        _ => None,
    }
}

/// venv 里某个包的安装目录（site-packages/<package>）。
fn venv_package_dir(data_dir: &Path, package: &str) -> Option<PathBuf> {
    let lib = data_dir.join("runtime/mlx-venv/lib");
    let entries = std::fs::read_dir(lib).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("python") {
            continue;
        }
        let candidate = entry.path().join(format!("site-packages/{package}"));
        if candidate.is_dir() {
            return Some(candidate);
        }
    }
    None
}

/// 由 mlx_lm.server / mlx_vlm.server 路径反推 runtime 的 site-packages/<package>/models 目录。
///
/// 兼容标准 venv（bin/ → lib/pythonX.Y/site-packages）与嵌入式 Python。
///
/// 实际应用里 `~/.foru/runtime/mlx_lm.server` 是指向 `runtime/mlx-venv/bin/`
/// 的软链，直接取 parent 会落在 runtime/ 根目录而非 venv，因此两条路径都试：
/// 先原样，再 `canonicalize()` 解析软链后的真实路径。
pub fn mlx_models_dir(program: &Path, package: &str) -> Option<PathBuf> {
    let direct = find_models_under(program, package);
    if direct.is_some() {
        return direct;
    }
    let resolved = std::fs::canonicalize(program).ok()?;
    find_models_under(&resolved, package)
}

/// 给定一个 mlx_lm.server / mlx_vlm.server 路径，向上两级找 venv 的
/// site-packages/<package>/models。
fn find_models_under(program: &Path, package: &str) -> Option<PathBuf> {
    let venv = program.parent()?.parent()?;
    let lib = venv.join("lib");
    let entries = std::fs::read_dir(lib).ok()?;
    for entry in entries.flatten() {
        if !entry.file_type().ok()?.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("python") {
            continue;
        }
        let candidate = entry.path().join(format!("site-packages/{package}/models"));
        if candidate.is_dir() {
            return Some(candidate);
        }
    }
    None
}

/// 某个 MLX 运行时已实现的模型架构（model_type）清单。
///
/// 直接读运行时的 `models/` 目录：`.py` 模块与子包各算一个架构名。
/// 用于「运行时中心」的架构支持查询：用户输入 config.json 里的 model_type，
/// 立刻知道该装哪个运行时，而不必等加载失败。
pub fn mlx_supported_model_types(data_dir: &Path, package: &str) -> Vec<String> {
    let binary = match package {
        "mlx_vlm" => venv_mlx_vlm_server(data_dir),
        _ => mlx_server_binary(data_dir).unwrap_or_default(),
    };
    let Some(models_dir) = mlx_models_dir(&binary, package) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(&models_dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('_') {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            names.push(name);
        } else if let Some(stem) = name.strip_suffix(".py") {
            names.push(stem.to_string());
        }
    }
    names.sort();
    names.dedup();
    names
}

fn run_version(program: &Path, args: &[&str]) -> String {
    let output = match std::process::Command::new(program).args(args).output() {
        Ok(out) => out,
        Err(_) => return String::new(),
    };
    let text = if output.status.success() {
        String::from_utf8_lossy(&output.stdout)
    } else {
        String::from_utf8_lossy(&output.stderr)
    };
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
        .chars()
        .take(120)
        .collect()
}

/// 运行时版本。Python 包用 importlib.metadata 读取，避免解析 pip freeze。
pub fn runtime_version(id: &str, data_dir: &Path) -> String {
    let python_version = |venv_python: PathBuf, package: &str| -> String {
        if !venv_python.is_file() {
            return String::new();
        }
        run_version(
            &venv_python,
            &[
                "-c",
                &format!(
                    "import importlib.metadata as m; print(m.version('{package}'))"
                ),
            ],
        )
    };
    match id {
        "llamacpp" => runtime_path(id, data_dir)
            .map(|p| run_version(&p, &["--version"]))
            .unwrap_or_default(),
        "mistralrs" => runtime_path(id, data_dir)
            .map(|p| run_version(&p, &["--version"]))
            .unwrap_or_default(),
        "ollama" => runtime_path(id, data_dir)
            .map(|p| run_version(&p, &["--version"]))
            .unwrap_or_default(),
        "mlx" => python_version(venv_python(&data_dir.join("runtime/mlx-venv")), "mlx-lm"),
        "mlx-vlm" => python_version(venv_python(&data_dir.join("runtime/mlx-venv")), "mlx-vlm"),
        "onnx" => python_version(
            if cfg!(windows) {
                data_dir.join("runtime/onnx-venv/Scripts/python.exe")
            } else {
                data_dir.join("runtime/onnx-venv/bin/python")
            },
            "onnxruntime-genai",
        ),
        _ => String::new(),
    }
}

pub fn runtime_size(id: &str, data_dir: &Path) -> u64 {
    // mlx-vlm 与 mlx-lm 共用同一个 venv：整体体积相同没有参考价值，
    // 这里只统计 mlx_vlm 这个包自己的占用。
    if id == "mlx-vlm" {
        return venv_package_dir(data_dir, "mlx_vlm")
            .map(|dir| crate::infra::scanner::dir_size(&dir))
            .unwrap_or(0);
    }
    let Some(path) = runtime_path(id, data_dir) else {
        return 0;
    };
    if path.is_file() {
        return std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    }
    match id {
        "mlx" => crate::infra::scanner::dir_size(&data_dir.join("runtime/mlx-venv")),
        "onnx" => crate::infra::scanner::dir_size(&data_dir.join("runtime/onnx-venv")),
        _ => 0,
    }
}

/// 取运行时版本/体积快照（带进程内缓存）。
///
/// 首次计算是同步重活（起 python 子进程读包版本 + 递归 stat 整个 venv），
/// 放进 `spawn_blocking` 以免占住 tokio worker 线程；之后命中缓存直接返回，
/// 打开「运行时中心」页不再重复付这份成本。
pub async fn runtime_probe(id: &str, data_dir: &Path) -> RuntimeProbe {
    if let Ok(cache) = probe_cache().lock() {
        if let Some(hit) = cache.get(id) {
            return hit.clone();
        }
    }
    let id_owned = id.to_string();
    let dir = data_dir.to_path_buf();
    let probe = tokio::task::spawn_blocking(move || compute_runtime_probe(&id_owned, &dir))
        .await
        .unwrap_or_default();
    if let Ok(mut cache) = probe_cache().lock() {
        cache.insert(id.to_string(), probe.clone());
    }
    probe
}

/// 同步计算探测结果（必须在 `spawn_blocking` 里调用）。
fn compute_runtime_probe(id: &str, data_dir: &Path) -> RuntimeProbe {
    RuntimeProbe {
        version: runtime_version(id, data_dir),
        size_bytes: runtime_size(id, data_dir),
        python_version: runtime_python_version(id, data_dir),
    }
}

/// 实时读取运行时版本（不走缓存）。
///
/// `ensure_*` 要拿它和运行时中心锁定的版本比对，缓存可能落后于用户在应用外
/// 手动 pip 升级的结果，所以这里必须实时算，并放进 `spawn_blocking` 以免
/// 占住 tokio worker 线程。
async fn runtime_version_live(id: &str, data_dir: &Path) -> String {
    let id = id.to_string();
    let dir = data_dir.to_path_buf();
    tokio::task::spawn_blocking(move || runtime_version(&id, &dir))
        .await
        .unwrap_or_default()
}

/// 在线检查上游最新版本：GitHub Releases / PyPI JSON。
/// 失败时返回空串，界面显示「检查失败」而不是误报「已是最新」。
pub async fn check_latest(client: &reqwest::Client, id: &str) -> String {
    let urls: Vec<String> = match id {
        "mistralrs" => vec![
            "https://api.github.com/repos/EricLBuehler/mistral.rs/releases/latest".into(),
        ],
        "mlx" => vec![
            "https://pypi.org/pypi/mlx-lm/json".into(),
            "https://pypi.tuna.tsinghua.edu.cn/pypi/mlx-lm/json".into(),
        ],
        "mlx-vlm" => vec![
            "https://pypi.org/pypi/mlx-vlm/json".into(),
            "https://pypi.tuna.tsinghua.edu.cn/pypi/mlx-vlm/json".into(),
        ],
        "onnx" => vec![
            "https://pypi.org/pypi/onnxruntime-genai/json".into(),
            "https://pypi.tuna.tsinghua.edu.cn/pypi/onnxruntime-genai/json".into(),
        ],
        "ollama" => vec!["https://api.github.com/repos/ollama/ollama/releases/latest".into()],
        _ => return String::new(),
    };
    for url in urls {
        // AppState.http 没有整体超时（下载大文件需要长连接），这里单独加短超时，
        // 避免版本检查时界面长时间卡住。
        let resp = match tokio::time::timeout(
            std::time::Duration::from_secs(RUNTIME_PROBE_TIMEOUT_SECS),
            client.get(&url).send(),
        )
        .await
        {
            Ok(Ok(resp)) => resp,
            _ => continue,
        };
        if !resp.status().is_success() {
            continue;
        }
        let Ok(json) = resp.json::<serde_json::Value>().await else {
            continue;
        };
        let version = if url.contains("api.github.com") {
            json.get("tag_name").and_then(|v| v.as_str())
        } else {
            json.pointer("/info/version").and_then(|v| v.as_str())
        };
        if let Some(v) = version {
            return v.trim().to_string();
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// mlx-vlm 版本比较：installed >= required 才算满足（按数字段逐段比较）。


    #[test]
    fn version_at_least_compares_numeric_segments() {
        assert!(version_at_least("0.8.4", "0.8.4"));
        assert!(version_at_least("0.8.5", "0.8.4"));
        assert!(version_at_least("0.9.0", "0.8.4"));
        assert!(version_at_least("1.0.0", "0.8.4"));
        assert!(!version_at_least("0.8.1", "0.8.4"));
        assert!(!version_at_least("0.7.9", "0.8.4"));
        assert!(!version_at_least("", "0.8.4"));
    }

    /// 版本锁定不能低于硬下限：mlx-vlm 0.8.1 没有 minicpm5_moe。
    #[test]
    fn required_mlx_vlm_version_never_below_floor() {
        // 未锁定 → 用内置下限。
        assert_eq!(resolve_required_mlx_vlm_version(""), MLX_VLM_VERSION);
        assert_eq!(resolve_required_mlx_vlm_version("   "), MLX_VLM_VERSION);
        // 锁到更高版本 → 用锁定值。
        assert_eq!(resolve_required_mlx_vlm_version("0.9.1"), "0.9.1");
        // 锁到低于下限 → 仍然用下限（否则新架构又加载不了）。
        assert_eq!(resolve_required_mlx_vlm_version("0.8.1"), MLX_VLM_VERSION);
        // GitHub 分支地址原样透传，不做版本比较。
        let branch = "git+https://github.com/Blaizzy/mlx-vlm@main";
        assert_eq!(resolve_required_mlx_vlm_version(branch), branch);
    }

    /// 架构清单：读运行时 models 目录里的 .py 与子包，合成 model_type 列表。
    #[test]
    fn models_dir_lists_modules_and_packages() {
        let root = std::env::temp_dir().join(format!("foru_arch_list_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("runtime/bin");
        let models = root.join("runtime/lib/python3.99/site-packages/mlx_lm/models");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(models.join("minicpm5_moe")).unwrap();
        std::fs::write(models.join("qwen3.py"), b"# stub\n").unwrap();
        std::fs::write(models.join("__init__.py"), b"# stub\n").unwrap();
        let program = bin.join("mlx_lm.server");
        std::fs::write(&program, b"#!/bin/sh\n").unwrap();

        let dir = mlx_models_dir(&program, "mlx_lm").expect("应定位到 models 目录");
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert!(names.contains(&"qwen3.py".to_string()), "{names:?}");
        assert!(names.contains(&"minicpm5_moe".to_string()), "{names:?}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn venv_python_uses_scripts_dir_on_windows() {
        let venv = Path::new("/tmp/mlx-venv");
        let python = venv_python(venv);
        if cfg!(windows) {
            assert!(python.ends_with("Scripts/python.exe"));
        } else {
            assert!(python.ends_with("bin/python"));
        }
        // 回归：安装/升级不应再依赖 venv/bin/pip（uv 创建的 venv 没有该文件）。
        assert!(!python.ends_with("pip"));
    }

    #[cfg(unix)]
    #[test]
    fn ensure_pip_bootstraps_uv_style_venv_without_pip_script() {
        use std::os::unix::fs::PermissionsExt;
        let temp = std::env::temp_dir().join(format!(
            "foru-ensure-pip-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let bin = temp.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let marker = temp.join("pip-ready");
        let python = bin.join("python");
        // 模拟 uv venv：没有 bin/pip；pip 模块在 ensurepip 前不可用。
        let script = format!(
            "#!/bin/sh\nif [ \"$1\" = \"-m\" ] && [ \"$2\" = \"pip\" ]; then\n  [ -f {} ]\n  exit $?\nfi\nif [ \"$1\" = \"-m\" ] && [ \"$2\" = \"ensurepip\" ]; then\n  touch {}\n  exit 0\nfi\nexit 0\n",
            marker.display(),
            marker.display()
        );
        std::fs::write(&python, script).unwrap();
        std::fs::set_permissions(&python, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!temp.join("pip").exists(), "前置条件：uv venv 没有 bin/pip 脚本");

        ensure_pip(&python, "测试运行时").unwrap();
        assert!(marker.exists(), "pip 缺失时应自动执行 ensurepip 引导");

        let _ = std::fs::remove_dir_all(&temp);
    }

    #[test]
    fn pip_direct_reference_detection() {
        // 普通版本号：必须走 `mlx-lm==<版本>`，不能被误判成 URL。
        assert!(!is_pip_direct_reference("0.32.2"));
        assert!(!is_pip_direct_reference("0.32.2.dev1"));
        assert!(!is_pip_direct_reference(""));
        // GitHub / VCS 引用：必须原样传给 pip。
        assert!(is_pip_direct_reference("git+https://github.com/cyxu0401/mlx-lm.git@xcy/add-minicpm5-moe"));
        assert!(is_pip_direct_reference("https://github.com/ml-explore/mlx-lm@main"));
        assert!(is_pip_direct_reference("mlx-lm @ git+https://github.com/x/y.git@br"));
        // 带前后空格也能识别。
        assert!(is_pip_direct_reference("  git+https://github.com/x/y.git  "));
    }

    #[test]
    fn mistralrs_asset_exists_on_supported_platforms() {
        match (std::env::consts::OS, std::env::consts::ARCH) {
            ("macos", "aarch64")
            | ("macos", "x86_64")
            | ("linux", "x86_64")
            | ("linux", "aarch64") => assert!(mistralrs_asset().is_some()),
            _ => assert!(mistralrs_asset().is_none()),
        }
    }

    #[test]
    fn runtime_pip_args_cover_domestic_and_overseas() {
        let auto = pip_index_args(&RuntimeConfig::default());
        assert!(auto.iter().any(|a| a == "https://pypi.org/simple"));
        assert!(auto.iter().any(|a| a.contains("tsinghua")));
        let cn = RuntimeConfig {
            pip_index: "tsinghua".into(),
            ..Default::default()
        };
        assert!(pip_index_args(&cn).iter().any(|a| a.contains("tsinghua")));
        let custom = RuntimeConfig {
            pip_index: "custom".into(),
            pip_custom: "https://mirror.local/simple".into(),
            ..Default::default()
        };
        assert!(pip_index_args(&custom).iter().any(|a| a == "https://mirror.local/simple"));
    }

    #[test]
    fn python_candidates_reject_impossible_version() {
        // 旧逻辑只检查 `-m venv --help`，会把 Python 3.9 当成满足 mlx-lm 0.32 的解释器。
        assert!(python_with_venv_min((99, 0)).is_none());
        if let Some(python) = which("python3") {
            if let Some(version) = python_version(&python) {
                assert!(version.0 >= 3);
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn output_tail_keeps_pip_error() {
        use std::os::unix::process::ExitStatusExt;
        let mut stderr = String::new();
        for i in 0..15 {
            stderr.push_str(&format!("noise {i}\n"));
        }
        stderr.push_str("ERROR: No matching distribution found for mlx-lm==0.32.2\n");
        let output = std::process::Output {
            status: std::process::ExitStatus::from_raw(0),
            stdout: Vec::new(),
            stderr: stderr.into_bytes(),
        };
        let tail = output_tail(&output);
        assert!(tail.contains("No matching distribution found"));
        assert!(!tail.contains("noise 0"));
    }

    #[test]
    fn github_proxy_is_fallback_only() {
        let url = "https://github.com/owner/repo/releases/download/v1/a.tar.gz";
        let urls = github_download_urls(url, "https://ghproxy.net");
        assert_eq!(urls.len(), 2);
        assert_eq!(urls[0], url);
        assert_eq!(urls[1], "https://ghproxy.net/github.com/owner/repo/releases/download/v1/a.tar.gz");
        assert_eq!(github_download_urls(url, "  ").len(), 1);
    }

    #[test]
    fn catalog_is_sorted_by_size() {
        let items = catalog();
        for pair in items.windows(2) {
            assert!(pair[0].size_gb <= pair[1].size_gb);
        }
    }

    /// 探测缓存：命中时不再起子进程重算；安装/升级后失效缓存能读到新值。
    #[test]
    fn runtime_probe_cache_hits_and_invalidates() {
        let tmp = std::env::temp_dir().join(format!(
            "foru-probe-cache-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let bin = tmp.join("runtime/mlx-venv/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let python = bin.join("python");
        // 假解释器：按参数区分「读包版本」与「读解释器版本」两种调用。
        let write_script = |version: &str| {
            std::fs::write(
                &python,
                format!(
                    "#!/bin/sh\ncase \"$*\" in\n*importlib*) echo \"{version}\" ;;\n*) echo \"3 12\" ;;\nesac\n"
                ),
            )
            .unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&python, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        };
        write_script("9.9.9");

        let rt = tokio::runtime::Runtime::new().unwrap();
        let first = rt.block_on(runtime_probe("mlx", &tmp));
        assert_eq!(first.version, "9.9.9");
        assert_eq!(first.python_version, "3.12");

        // 底层脚本变了，但缓存未失效前仍应返回旧值（说明没有重新起子进程）。
        write_script("8.8.8");
        let cached = rt.block_on(runtime_probe("mlx", &tmp));
        assert_eq!(cached.version, "9.9.9", "命中缓存时不应重新探测");

        // 安装/升级后调用失效，必须重新计算并读到新版本。
        invalidate_runtime_probe("mlx");
        let fresh = rt.block_on(runtime_probe("mlx", &tmp));
        assert_eq!(fresh.version, "8.8.8");

        invalidate_runtime_probe("mlx");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// 自动安装后的 venv 路径应被 mlx_server_binary 识别（无需真实安装）。
    #[test]
    fn mlx_binary_finds_auto_installed_venv() {
        let tmp = std::env::temp_dir().join(format!("foru-mlx-venv-test-{}", std::process::id()));
        let bin = tmp.join("runtime/mlx-venv/bin");
        std::fs::create_dir_all(&bin).ok();
        let server = bin.join("mlx_lm.server");
        std::fs::write(&server, b"#!/bin/sh\n").ok();
        // data_dir 就是 tmp；mlx_server_binary 会查 tmp/runtime/mlx-venv/bin/mlx_lm.server。
        let found = mlx_server_binary(&tmp);
        let _ = std::fs::remove_dir_all(&tmp);
        assert!(found.is_some(), "应识别自动安装到 venv 的 mlx_lm.server");
        assert!(found.unwrap().ends_with("mlx_lm.server"));
    }

    /// 内置资源目录一旦设置，应优先于 data_dir / 系统路径被查找。
    /// 用真实项目资源目录（prepare-engines.sh 产物）验证；若资源未准备则跳过。
    #[test]
    fn bundled_llama_server_is_discoverable() {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let bundled = manifest.join("resources/engine/llama/llama-server");
        if !bundled.is_file() {
            eprintln!("跳过：内置 llama-server 未准备，先运行 scripts/prepare-engines.sh");
            return;
        }
        set_resource_dir(manifest.to_path_buf());
        let found = llama_server_binary(Path::new("/nonexistent-data-dir"));
        assert!(found.is_some(), "应能从内置资源找到 llama-server");
        assert!(found.unwrap().ends_with("llama-server"));
    }

    #[test]
    fn symlink_exe_includes_real_binary_dir() {
        // macOS current_exe() 会返回软链路径，必须同时把软链解析后的真实目录
        // 加入候选，否则 ~/.local/bin/foru 启动时找不到内置 llama-server。
        let temp = std::env::temp_dir().join(format!(
            "foru-symlink-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let real = temp.join("real").join("foru");
        let link = temp.join("bin").join("foru");
        std::fs::create_dir_all(real.parent().unwrap()).unwrap();
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::fs::write(&real, b"stub").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let dirs = exe_dirs_for(&link);
        // canonicalize 也会解析 /tmp -> /private/tmp，因此比较 canonical 后的真实目录。
        let real_dir = std::fs::canonicalize(real.parent().unwrap()).unwrap();
        assert!(dirs.contains(&real_dir));
        assert!(dirs.contains(&link.parent().unwrap().to_path_buf()));
        std::fs::remove_dir_all(temp).unwrap();
    }

    #[test]
    fn release_bundle_path_is_in_candidates() {
        let resources = Path::new("/Applications/ForU.app/Contents/Resources");
        let candidates = bundled_candidates(Some(resources), None, "llama", "llama-server");
        assert!(candidates.iter().any(|p| p
            == Path::new("/Applications/ForU.app/Contents/Resources/resources/engine/llama/llama-server")));

        let macos = Path::new("/Applications/ForU.app/Contents/MacOS");
        let candidates = bundled_candidates(None, Some(macos), "llama", "llama-server");
        assert!(candidates.iter().any(|p| p
            == Path::new("/Applications/ForU.app/Contents/MacOS/../Resources/resources/engine/llama/llama-server")));
    }

    /// dev 模式：resource_dir 为空时，仍需从 target/<profile>/resources/engine 找到内置引擎，
    /// 否则每次改代码都要打包才能加载模型。
    #[test]
    fn dev_target_resources_path_is_in_candidates() {
        // 仅验证路径拼接逻辑，用一个中性的假 dev 目录即可，不指向真实编译产物。
        let exe_dir = Path::new("/fake/foru-dev/debug");
        let candidates = bundled_candidates(None, Some(exe_dir), "llama", "llama-server");
        assert!(candidates.iter().any(|p| p
            == Path::new("/fake/foru-dev/debug/resources/engine/llama/llama-server")));
    }
}
