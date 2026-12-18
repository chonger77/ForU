//! 应用共享状态（§M0.2 / §10）。

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use serde::Serialize;
use tauri::{AppHandle, Manager};
use tokio::sync::oneshot;

use crate::constants::{
    APP_DIR_NAME, CACHE_DIR_NAME, DB_FILE_NAME, DIAGNOSTICS_DIR_NAME, DOWNLOAD_SEGMENTS,
    ENGINE_PID_FILE, LEGACY_APP_IDENTIFIER, LOGS_DIR_NAME,
};
use crate::engine::adapter::CancelToken;
use crate::engine::manager::EngineManager;
use crate::engine::services::ServicePool;
use crate::error::AppResult;
use crate::infra::db::{self, Db};
use crate::infra::downloader::DownloadPool;
use crate::platform::{self, HardwareProfile};

/// 单轮请求的诊断记录（内存环形缓冲，不落盘、不含聊天正文，避免泄露敏感信息）。
/// 用途：让用户在诊断中心核对"软件实际发出的请求"与终端基准的差异。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestTrace {
    pub id: String,
    pub session_id: String,
    pub model_id: String,
    pub backend: String,
    pub behavior_mode: String,
    /// 实际写入请求体的采样参数描述（原生模式为 "model defaults"）。
    pub options_summary: String,
    /// 是否注入 system 消息（只记布尔，不记正文）。
    pub has_system: bool,
    /// 是否附带工具定义。
    pub has_tools: bool,
    pub message_count: usize,
    pub started_at_ms: i64,
    /// 首 token 延迟（毫秒）；后端以首个非空增量为准。
    ///
    /// 注意口径：这是**引擎侧**的首 token 延迟，锚点在「引擎就绪、提示词组装
    /// 完毕」之后，因此**不含模型加载与提示词组装耗时**，只是 prefill + 首字。
    /// 用户实际感知到的端到端首字延迟见 `ttft_total_ms`。
    pub ttft_ms: Option<i64>,
    /// 端到端首字延迟（毫秒）：从「用户按下发送」到首个可见 token。
    ///
    /// 含模型冷加载、提示词组装、prefill 与首字——这才是用户等的那段时间，
    /// 也是与终端基准（同样从提交请求算起）可比的口径。
    pub ttft_total_ms: Option<i64>,
    pub duration_ms: i64,
    pub prompt_tokens: Option<i64>,
    pub completion_tokens: Option<i64>,
    /// 后端实际返回的思考字符数；0 表示本轮没有思考输出。
    pub thinking_chars: usize,
    pub finished: String, // done | error | cancelled
    pub error: Option<String>,
}

/// 请求诊断环形缓冲：只保留最近 N 条，防止内存无限增长。
#[derive(Default)]
pub struct RequestTraceLog {
    traces: Mutex<VecDeque<RequestTrace>>,
}

impl RequestTraceLog {
    const CAP: usize = 50;

    pub fn push(&self, trace: RequestTrace) {
        if let Ok(mut q) = self.traces.lock() {
            if q.len() >= Self::CAP {
                q.pop_front();
            }
            q.push_back(trace);
        }
    }

    pub fn list(&self) -> Vec<RequestTrace> {
        self.traces
            .lock()
            .map(|q| q.iter().rev().cloned().collect())
            .unwrap_or_default()
    }
}

/// 上次诊断的指纹快照：用于「与上次相比新增/已修复」的对比（去重缓存）。
/// 只存稳定指纹，不存整份报告，内存开销可以忽略。
#[derive(Debug, Clone, Default)]
pub struct DiagnosticsSnapshot {
    pub command: String,
    pub keys: HashSet<String>,
}

/// 按会话保存最近一次诊断指纹。
#[derive(Default)]
pub struct DiagnosticsCache {
    inner: Mutex<HashMap<String, DiagnosticsSnapshot>>,
}

impl DiagnosticsCache {
    pub fn get(&self, session_id: &str) -> Option<DiagnosticsSnapshot> {
        self.inner
            .lock()
            .ok()
            .and_then(|map| map.get(session_id).cloned())
    }

    pub fn remember(&self, session_id: &str, command: &str, keys: HashSet<String>) {
        if let Ok(mut map) = self.inner.lock() {
            map.insert(
                session_id.to_string(),
                DiagnosticsSnapshot {
                    command: command.to_string(),
                    keys,
                },
            );
        }
    }

    pub fn clear(&self, session_id: &str) {
        if let Ok(mut map) = self.inner.lock() {
            map.remove(session_id);
        }
    }
}

/// 用户对一次工具操作审批的选择。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalDecision {
    /// 仅本次允许。
    Allow,
    /// 本会话内允许这一类操作（write / run）。
    AllowSession,
    /// 拒绝本次操作（可附带用户补充说明，回灌给模型调整方案）。
    Deny(Option<String>),
}

impl ApprovalDecision {
    pub fn parse(raw: &str, reason: Option<String>) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "allow" | "once" => Self::Allow,
            "allow_session" | "allow-session" | "session" | "always" => Self::AllowSession,
            _ => Self::Deny(
                reason
                    .map(|text| text.trim().to_string())
                    .filter(|text| !text.is_empty()),
            ),
        }
    }
}

/// 工具操作审批代理。
///
/// 后端在写文件/执行命令前登记一个 oneshot 等待器并向前端推送审批请求；
/// 用户点击后由 `agent_approval_respond` 唤醒等待中的聊天流。
/// 这样审批不会占用线程，也不会让模型拿到「假装成功」的结果。
/// 本会话内某类操作的放行额度。用户点一次「本会话允许此类」不是无限放行，
/// 而是放行有限次数；额度用尽后重新逐次确认，避免一次误点等于永久授权。
#[derive(Debug, Clone, Copy)]
struct AllowQuota {
    remaining: u32,
}

#[derive(Default)]
pub struct ApprovalBroker {
    waiters: Mutex<HashMap<String, oneshot::Sender<ApprovalDecision>>>,
    /// 本会话内已放行的操作类别与剩余额度：session_id -> {category -> quota}。
    /// 只存在内存里，重启应用后恢复为逐次确认。
    allow: Mutex<HashMap<String, HashMap<String, AllowQuota>>>,
}

/// 一次「本会话允许此类」放行的操作次数上限。
const SESSION_ALLOW_BUDGET: u32 = 20;

impl ApprovalBroker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, id: &str) -> AppResult<oneshot::Receiver<ApprovalDecision>> {
        let (tx, rx) = oneshot::channel();
        let mut waiters = self
            .waiters
            .lock()
            .map_err(|_| crate::error::AppError::Config("审批状态锁异常".into()))?;
        waiters.insert(id.to_string(), tx);
        Ok(rx)
    }

    /// 回应一次审批；返回 false 表示该请求已超时或已被处理。
    pub fn respond(&self, id: &str, decision: ApprovalDecision) -> bool {
        let sender = self
            .waiters
            .lock()
            .ok()
            .and_then(|mut map| map.remove(id));
        match sender {
            Some(tx) => tx.send(decision).is_ok(),
            None => false,
        }
    }

    /// 等待超时/取消后清理登记，避免后续回应命中过期请求。
    pub fn forget(&self, id: &str) {
        if let Ok(mut map) = self.waiters.lock() {
            map.remove(id);
        }
    }

    /// 用户点了「本会话允许此类」：给该类别发放有限额度。重复点击会补充额度，
    /// 但不是永久授权——额度用尽后必须重新确认。
    pub fn allow_session(&self, session_id: &str, category: &str) {
        if let Ok(mut map) = self.allow.lock() {
            let quotas = map.entry(session_id.to_string()).or_default();
            quotas
                .entry(category.to_string())
                .and_modify(|quota| quota.remaining = SESSION_ALLOW_BUDGET)
                .or_insert(AllowQuota { remaining: SESSION_ALLOW_BUDGET });
        }
    }

    /// 检查该类操作是否仍在放行额度内，并消耗一次额度。
    /// 用「检查即消耗」而非单纯查询：调用方每次执行前都会询问，额度随实际执行递减。
    pub fn take_allowed(&self, session_id: &str, category: &str) -> bool {
        if let Ok(mut map) = self.allow.lock() {
            if let Some(quota) = map
                .get_mut(session_id)
                .and_then(|quotas| quotas.get_mut(category))
            {
                if quota.remaining > 0 {
                    quota.remaining -= 1;
                    return true;
                }
            }
        }
        false
    }
}

#[derive(Debug, Clone)]
pub struct AppPaths {
    /// 应用数据目录（~/.foru）：数据库、模型、运行时、日志、诊断——全部统一管理。
    pub data_dir: PathBuf,
    pub db_path: PathBuf,
    pub models_dir: PathBuf,
    /// 「仅下载文件」落盘目录：与模型库隔离，扫描器不会把它当成可加载模型。
    pub downloads_dir: PathBuf,
    pub diagnostics_dir: PathBuf,
    #[allow(dead_code)]
    pub logs_dir: PathBuf,
    pub engine_pid_file: PathBuf,
}

impl AppPaths {
    pub fn resolve(app: &AppHandle) -> AppResult<Self> {
        Self::from_data_dir(resolve_data_dir(app)?)
    }

    /// CLI headless 模式：不依赖 AppHandle，按同样的目录规则解析路径。
    /// `resolve_data_dir` 本身忽略 app 参数（只用 `~/.foru`），因此这里行为一致。
    pub fn resolve_headless() -> AppResult<Self> {
        let home = dirs::home_dir()
            .ok_or_else(|| crate::error::AppError::Config("无法定位用户主目录".into()))?;
        let data_dir = home.join(APP_DIR_NAME);
        // 复用迁移逻辑：CLI 首次单独启动时也要能把旧目录迁移过来。
        if let Some(base) = dirs::data_dir() {
            let legacy = base.join(LEGACY_APP_IDENTIFIER);
            if !data_dir.join(DB_FILE_NAME).exists() && legacy.join(DB_FILE_NAME).exists() {
                migrate_data_dir(&legacy, &data_dir)?;
            }
        }
        Self::from_data_dir(data_dir)
    }

    fn from_data_dir(data_dir: PathBuf) -> AppResult<Self> {
        std::fs::create_dir_all(&data_dir)?;

        // 统一到 ~/.foru：若上一版本把 runtime/logs/diagnostics 拆到了
        // ~/.cache/foru，这里把它们搬回来，保证所有应用数据只有一个根目录。
        migrate_cache_back_to_data(&data_dir)?;

        let models_dir = data_dir.join(crate::constants::MODELS_DIR_NAME);
        let downloads_dir = data_dir.join(crate::constants::DOWNLOADS_DIR_NAME);
        let diagnostics_dir = data_dir.join(DIAGNOSTICS_DIR_NAME);
        let logs_dir = data_dir.join(LOGS_DIR_NAME);
        for dir in [&models_dir, &downloads_dir, &diagnostics_dir, &logs_dir] {
            std::fs::create_dir_all(dir)?;
        }

        Ok(Self {
            db_path: data_dir.join(DB_FILE_NAME),
            models_dir,
            downloads_dir,
            diagnostics_dir,
            logs_dir,
            engine_pid_file: data_dir.join(ENGINE_PID_FILE),
            data_dir,
        })
    }
}

/// 把上一版本拆到 ~/.cache/foru 的 runtime / logs / diagnostics 搬回 ~/.foru。
/// 目标不存在时原子 rename（同盘瞬时）；目标已存在时逐项复制，源目录改名保留备份。
fn migrate_cache_back_to_data(data_dir: &Path) -> AppResult<()> {
    let home = match dirs::home_dir() {
        Some(h) => h,
        None => return Ok(()),
    };
    migrate_cache_back(data_dir, &home.join(CACHE_DIR_NAME))
}

/// 实际的回归迁移逻辑，cache_dir 可注入，便于单测。
fn migrate_cache_back(data_dir: &Path, cache_dir: &Path) -> AppResult<()> {
    if !cache_dir.exists() {
        return Ok(());
    }
    for name in ["runtime", LOGS_DIR_NAME, DIAGNOSTICS_DIR_NAME] {
        let from = cache_dir.join(name);
        if !from.exists() {
            continue;
        }
        let to = data_dir.join(name);
        if to.exists() {
            // 目标已存在（用户可能已在 .foru 下重建），源目录留作备份，不覆盖。
            continue;
        }
        log::info!("回归统一目录：{} -> {}", from.display(), to.display());
        if let Err(e) = std::fs::rename(&from, &to) {
            log::warn!("目录原子迁移失败（{}），回退复制", e);
            copy_dir_recursive(&from, &to)?;
            rename_as_backup(&from)?;
        }
    }
    Ok(())
}

/// 解析数据目录：新版本统一放到用户主目录下的 `~/.foru`（对齐 ~/.ollama、~/.lmstudio）。
///
/// 注意：应用 identifier 已从 `com.localllm.desktop` 改为 `com.foru.desktop`，
/// `app.path().app_data_dir()` 会指向新的位置，无法用它找到历史数据。
/// 因此旧目录必须按旧 identifier 显式构造，并在首次启动时整体迁移过来。
fn resolve_data_dir(_app: &AppHandle) -> AppResult<PathBuf> {
    let home = dirs::home_dir()
        .ok_or_else(|| crate::error::AppError::Config("无法定位用户主目录".into()))?;
    let new_dir = home.join(APP_DIR_NAME);

    // 旧目录：macOS ~/Library/Application Support/com.localllm.desktop，
    // Windows %APPDATA%\com.localllm.desktop，Linux ~/.local/share/com.localllm.desktop。
    if let Some(base) = dirs::data_dir() {
        let legacy = base.join(LEGACY_APP_IDENTIFIER);
        // 只有新目录还没有数据库、且旧目录确实有数据时才迁移，避免覆盖新数据。
        if !new_dir.join(DB_FILE_NAME).exists() && legacy.join(DB_FILE_NAME).exists() {
            migrate_data_dir(&legacy, &new_dir)?;
        }
    }
    Ok(new_dir)
}

/// 把旧数据目录迁移到新位置。优先原子 rename（同盘、瞬时、WAL 文件一起搬走保证一致）；
/// 目标已存在时回退为逐项复制，成功后把旧目录改名保留为 `.migrated` 备份，绝不直接删除。
fn migrate_data_dir(from: &Path, to: &Path) -> AppResult<()> {
    log::info!("迁移应用数据：{} -> {}", from.display(), to.display());

    if !to.exists() {
        if let Err(e) = std::fs::rename(from, to) {
            log::warn!("原子迁移失败（{}），回退逐项复制", e);
            copy_dir_recursive(from, to)?;
            rename_as_backup(from)?;
        }
        return Ok(());
    }

    // 目标目录已存在但不完整：逐项复制，不覆盖已存在文件。
    copy_dir_recursive(from, to)?;
    rename_as_backup(from)?;
    Ok(())
}

/// 递归复制目录内容；已存在的同名文件不覆盖，保证新目录数据优先。
fn copy_dir_recursive(from: &Path, to: &Path) -> AppResult<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let src = entry.path();
        let dst = to.join(entry.file_name());
        if src.is_dir() {
            copy_dir_recursive(&src, &dst)?;
        } else if !dst.exists() {
            std::fs::copy(&src, &dst)?;
        }
    }
    Ok(())
}

/// 迁移成功后把旧目录改名保留为备份，便于回滚；改名失败不影响主流程。
fn rename_as_backup(from: &Path) -> AppResult<()> {
    let mut backup = from.to_path_buf();
    backup.set_extension("migrated");
    match std::fs::rename(from, &backup) {
        Ok(()) => {
            log::info!("旧数据目录已保留为备份：{}", backup.display());
            Ok(())
        }
        Err(e) => {
            log::warn!("旧目录备份改名失败（{}），原目录保留：{}", e, from.display());
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "foru_migrate_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&p);
        p
    }

    #[test]
    fn migrates_legacy_dir_atomically() {
        let root = unique_dir("atomic");
        let from = root.join("com.localllm.desktop");
        let to = root.join(".foru");
        std::fs::create_dir_all(from.join("models")).unwrap();
        std::fs::write(from.join(DB_FILE_NAME), "db-bytes").unwrap();
        std::fs::write(from.join("local.db-wal"), "wal-bytes").unwrap();
        std::fs::write(from.join("models/weights.gguf"), "weights").unwrap();

        migrate_data_dir(&from, &to).unwrap();

        assert_eq!(std::fs::read(to.join(DB_FILE_NAME)).unwrap(), b"db-bytes");
        assert_eq!(std::fs::read(to.join("local.db-wal")).unwrap(), b"wal-bytes");
        assert_eq!(std::fs::read(to.join("models/weights.gguf")).unwrap(), b"weights");
        assert!(!from.exists(), "原子迁移后旧目录应消失");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn migrates_cache_back_from_cache_to_data() {
        let root = unique_dir("cache-back");
        let data_dir = root.join(".foru");
        let cache_dir = root.join(".cache/foru");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(cache_dir.join("runtime/mlx-venv")).unwrap();
        std::fs::write(cache_dir.join("runtime/mlx-venv/mlx_lm.server"), "bin").unwrap();
        std::fs::write(data_dir.join(DB_FILE_NAME), "db-bytes").unwrap();

        migrate_cache_back(&data_dir, &cache_dir).unwrap();

        assert_eq!(
            std::fs::read(data_dir.join("runtime/mlx-venv/mlx_lm.server")).unwrap(),
            b"bin"
        );
        assert!(!cache_dir.join("runtime").exists(), "旧缓存目录应已迁回");
        assert_eq!(
            std::fs::read(data_dir.join(DB_FILE_NAME)).unwrap(),
            b"db-bytes",
            "用户数据不应被迁移影响"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cache_back_migration_skips_when_target_exists() {
        let root = unique_dir("cache-back-exists");
        let data_dir = root.join(".foru");
        let cache_dir = root.join(".cache/foru");
        std::fs::create_dir_all(data_dir.join("logs")).unwrap();
        std::fs::write(data_dir.join("logs/current.log"), "current").unwrap();
        std::fs::create_dir_all(cache_dir.join("logs")).unwrap();
        std::fs::write(cache_dir.join("logs/old.log"), "old").unwrap();

        migrate_cache_back(&data_dir, &cache_dir).unwrap();

        assert_eq!(std::fs::read(data_dir.join("logs/current.log")).unwrap(), b"current");
        assert!(!data_dir.join("logs/old.log").exists(), "目标已存在时不应覆盖");
        assert!(cache_dir.join("logs/old.log").exists(), "目标已存在时源目录保留作备份");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn copy_migration_keeps_backup_and_does_not_overwrite() {
        let root = unique_dir("copy");
        let from = root.join("com.localllm.desktop");
        let to = root.join(".foru");
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(from.join(DB_FILE_NAME), "new-db").unwrap();
        // 目标已存在同名文件时应保留目标版本，不被旧数据覆盖。
        std::fs::write(to.join(DB_FILE_NAME), "existing-db").unwrap();
        std::fs::write(from.join("extra.txt"), "extra").unwrap();

        migrate_data_dir(&from, &to).unwrap();

        assert_eq!(std::fs::read(to.join(DB_FILE_NAME)).unwrap(), b"existing-db");
        assert_eq!(std::fs::read(to.join("extra.txt")).unwrap(), b"extra");
        assert!(!from.exists(), "旧目录应改名为备份");
        assert!(root.join("com.localllm.migrated").exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// 当前生效的模型目录：设置页自定义路径优先，否则用默认目录。
/// 路径必须是绝对路径；无效值静默回退，避免设置页写错导致全盘扫描失败。
/// 独立成函数供 EngineManager（草稿模型发现）等无 AppState 的调用方复用。
pub fn resolve_models_dir(db: &Db, default_dir: &Path) -> PathBuf {
    let configured = db
        .lock()
        .ok()
        .and_then(|conn| db::kv_get(&conn, super::commands::settings::SETTINGS_KEY).ok())
        .flatten()
        .and_then(|raw| serde_json::from_str::<crate::types::AppSettings>(&raw).ok())
        .map(|settings| settings.models_dir)
        .filter(|dir| !dir.trim().is_empty());
    match configured {
        Some(dir) => {
            let path = PathBuf::from(dir);
            if path.is_absolute() {
                path
            } else {
                default_dir.to_path_buf()
            }
        }
        None => default_dir.to_path_buf(),
    }
}

pub struct AppState {
    pub db: Db,
    pub engine: Arc<EngineManager>,
    pub downloads: Arc<DownloadPool>,
    pub hw: HardwareProfile,
    pub paths: AppPaths,
    pub http: reqwest::Client,
    /// 当前生成取消令牌：无 turnId 的取消（全局停止）使用。
    pub chat_cancel: Mutex<CancelToken>,
    /// 按 turnId 登记的活跃取消令牌：带 turnId 的取消只作用于对应轮次，
    /// 不会误杀其它会话/排队消息正在进行的生成。
    pub chat_cancel_by_turn: Mutex<HashMap<String, CancelToken>>,
    /// 早于后端登记本轮流就到达的取消请求，按 turnId 去重并设上限。
    pub cancelled_chat_turns: Mutex<HashSet<String>>,
    /// 全局停止的代次。chat_send 在入口记录快照，加载/排队窗口比对代次即可
    /// 立即响应「停止」，不必等 CancelToken 注册（那发生在拿到单槽位之后）。
    pub global_cancel_epoch: AtomicU64,
    /// 由本应用启动的外部服务子进程（Ollama / LM Studio）。
    pub services: Arc<ServicePool>,
    /// 对外 OpenAI 兼容 API 服务（设置开关控制）。
    pub api: Arc<crate::api_server::ApiServer>,
    /// 最近 N 轮请求的诊断记录（内存、脱敏）。
    pub traces: Arc<RequestTraceLog>,
    /// 工具操作审批：写文件/执行命令前等待用户确认。
    pub approvals: Arc<ApprovalBroker>,
    /// P3.2 B1：per-session 执行门闩。同一任务最多一个活动 turn，覆盖整个 turn 生命周期。
    pub task_latches: Arc<crate::infra::task::TaskLatches>,
    /// 最近一次结构化诊断的指纹：用于新增/已修复对比与去重。
    pub diagnostics: Arc<DiagnosticsCache>,
    /// 上下文预算的 token 校准系数：key=model_id，value=实测/估算比。
    /// 用引擎回报的 prompt_tokens 不断修正本地保守估算，让长会话预算更贴近真实 tokenizer。
    pub token_calibration: crate::engine::context_budget::CalibrationStore,
}

impl AppState {
    pub fn new(app: &AppHandle, db_conn: rusqlite::Connection, paths: AppPaths) -> AppResult<Self> {
        // 让引擎查找能定位内置运行时（dev=src-tauri/resources，release=Contents/Resources）。
        if let Ok(res) = app.path().resource_dir() {
            log::info!("应用资源目录: {:?}", res);
            crate::engine::registry::set_resource_dir(res);
        }
        // 运行时中心配置（镜像源 / 固定版本）在启动时载入内存缓存，
        // 后续按需加载引擎时直接读取，不必每次查库。
        let runtime_config = crate::engine::registry::load_runtime_config(&db_conn);
        crate::engine::registry::set_runtime_config(runtime_config);
        let db: Db = Arc::new(std::sync::Mutex::new(db_conn));
        let http = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(15))
            // HTTP/2 多路复用：同一主机多段请求共享连接，减少握手开销。
            .http2_keep_alive_interval(std::time::Duration::from_secs(20))
            .http2_keep_alive_timeout(std::time::Duration::from_secs(10))
            // 分段下载会同时打开多条连接，放大空闲池。
            .pool_max_idle_per_host(DOWNLOAD_SEGMENTS * 2)
            .pool_idle_timeout(std::time::Duration::from_secs(90))
            .tcp_keepalive(std::time::Duration::from_secs(30))
            .user_agent(crate::constants::USER_AGENT)
            .build()
            .map_err(|e| crate::error::AppError::Http(format!("HTTP 客户端初始化失败: {e}")))?;
        let hw = platform::probe();
        let engine = EngineManager::new(
            Some(app.clone()),
            db.clone(),
            http.clone(),
            paths.clone(),
            hw.clone(),
        );
        Ok(Self {
            db,
            engine,
            downloads: Arc::new(DownloadPool::new()),
            hw,
            paths,
            http,
            chat_cancel: Mutex::new(CancelToken::new()),
            chat_cancel_by_turn: Mutex::new(HashMap::new()),
            cancelled_chat_turns: Mutex::new(HashSet::new()),
            global_cancel_epoch: AtomicU64::new(0),
            services: Arc::new(ServicePool::new()),
            api: Arc::new(crate::api_server::ApiServer::new()),
            traces: Arc::new(RequestTraceLog::default()),
            approvals: Arc::new(ApprovalBroker::new()),
            task_latches: Arc::new(crate::infra::task::TaskLatches::default()),
            diagnostics: Arc::new(DiagnosticsCache::default()),
            token_calibration: std::sync::Mutex::new(HashMap::new()),
        })
    }

    /// 测试专用：构造一个无 GUI、无 sidecar 的真实 AppState。
    /// 仅供 P5.3 上下文验收用真实本地模型跑 production 压缩/预算路径。
    #[cfg(test)]
    pub(crate) fn new_for_test(db_conn: rusqlite::Connection, paths: AppPaths) -> Self {
        let db: Db = Arc::new(Mutex::new(db_conn));
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(120))
            .build()
            .expect("test http client");
        let hw = platform::probe();
        let engine = EngineManager::new(None, db.clone(), http.clone(), paths.clone(), hw.clone());
        Self {
            db,
            engine,
            downloads: Arc::new(DownloadPool::new()),
            hw,
            paths,
            http,
            chat_cancel: Mutex::new(CancelToken::new()),
            chat_cancel_by_turn: Mutex::new(HashMap::new()),
            cancelled_chat_turns: Mutex::new(HashSet::new()),
            global_cancel_epoch: AtomicU64::new(0),
            services: Arc::new(ServicePool::new()),
            api: Arc::new(crate::api_server::ApiServer::new()),
            traces: Arc::new(RequestTraceLog::default()),
            approvals: Arc::new(ApprovalBroker::new()),
            task_latches: Arc::new(crate::infra::task::TaskLatches::default()),
            diagnostics: Arc::new(DiagnosticsCache::default()),
            token_calibration: std::sync::Mutex::new(HashMap::new()),
        }
    }

    /// 当前生效的模型目录：设置页自定义路径优先，否则用默认 ~/.foru/models。
    /// 路径必须是绝对路径；无效值静默回退，避免设置页写错导致全盘扫描失败。
    pub fn models_dir(&self) -> PathBuf {
        resolve_models_dir(&self.db, &self.paths.models_dir)
    }

    /// 仅下载目录：固定放在应用数据目录下，不受用户自定义模型目录影响。
    pub fn downloads_dir(&self) -> PathBuf {
        self.paths.downloads_dir.clone()
    }

    pub fn kv(&self, key: &str) -> AppResult<Option<String>> {
        let conn = self
            .db
            .lock()
            .map_err(|_| crate::error::AppError::Db("数据库锁已中毒".into()))?;
        db::kv_get(&conn, key)
    }

    pub fn kv_set(&self, key: &str, value: &str) -> AppResult<()> {
        let conn = self
            .db
            .lock()
            .map_err(|_| crate::error::AppError::Db("数据库锁已中毒".into()))?;
        db::kv_set(&conn, key, value)
    }
}
