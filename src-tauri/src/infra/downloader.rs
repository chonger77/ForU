//! 模型下载器：HF 源 + hf-mirror 兜底、Range 断点续传、并发 2、sha256 校验（M2.2）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use futures_util::stream::FuturesUnordered;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tauri::ipc::Channel;
use tokio::io::AsyncWriteExt;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};

use crate::constants::{
    DOWNLOAD_CHUNK_BYTES, DOWNLOAD_CONCURRENCY, DOWNLOAD_LARGE_FILE_BYTES, DOWNLOAD_PROBE_TIMEOUT_SECS,
    DOWNLOAD_PROGRESS_MS, DOWNLOAD_SEGMENTS, DOWNLOAD_SEGMENTS_LARGE, DOWNLOAD_SEGMENTS_MAX,
    DOWNLOAD_SEGMENT_MIN_BYTES, HF_ENDPOINT, HF_MIRROR_ENDPOINT, USER_AGENT,
};
use crate::error::{AppError, AppResult};
use crate::infra::db::{self, Db};
use crate::infra::fsutil::{now_ms, safe_file_name};
use crate::infra::{hash, scanner, store};
use crate::types::ModelRecord;

/// 查询目标目录所在文件系统的可用字节数。用 statvfs 读取（macOS/Linux），
/// 失败返回 None（不阻断下载）。Windows 无 statvfs，回退 None 跳过预检。
#[cfg(unix)]
pub(crate) fn available_disk_bytes(path: &Path) -> Option<u64> {
    use std::ffi::CString;
    let probe = if path.exists() { path } else { Path::new("/") };
    let cpath = CString::new(probe.as_os_str().as_encoded_bytes()).ok()?;
    unsafe {
        let mut stat: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(cpath.as_ptr(), &mut stat) != 0 {
            return None;
        }
        // 先转 u64 再乘：32 位 fsblkcnt_t × frsize 在 20GB+ 磁盘上会溢出 u32。
        Some((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
    }
}

#[cfg(not(unix))]
pub(crate) fn available_disk_bytes(_path: &Path) -> Option<u64> {
    None
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadRequest {
    pub repo: Option<String>,
    pub file: Option<String>,
    pub url: Option<String>,
    pub file_name: Option<String>,
    pub expected_sha256: Option<String>,
    /// 是否优先走国内镜像。
    #[serde(default)]
    pub prefer_mirror: bool,
    /// 来源 hf / modelscope；hf 默认。用于按来源构造 resolve 直链。
    #[serde(default)]
    pub source: Option<String>,
    /// 分支/修订版本；缺省 hf=main、modelscope=master。
    #[serde(default)]
    pub revision: Option<String>,
    /// 多文件 bundle（MLX 目录或 GGUF 主模型 + mmproj），下载到同一子目录并注册为一个模型。
    #[serde(default)]
    pub files: Option<Vec<String>>,
    /// bundle 的子目录名。缺省用仓库名；GGUF 模型包显式传主模型文件名，
    /// 保证主权重与视觉投影归属同一个模型目录。
    #[serde(default)]
    pub bundle_name: Option<String>,
    /// bundle 中按文件分别校验 sha256（键为仓库相对路径）。
    #[serde(default)]
    pub expected_sha256_by_file: Option<HashMap<String, String>>,
    /// 仅下载文件：落到独立的 downloads 目录，不写模型库、不触发扫描。
    /// 用于「只想借解析和下载加速，不在本软件运行」的仓库。
    #[serde(default)]
    pub download_only: bool,
    /// 「重新下载」已完成任务时覆盖同名文件；默认 false 以免误删用户数据。
    #[serde(default)]
    pub overwrite_existing: bool,
    /// 用户最初粘贴的原始地址；下载完成后写入模型记录，供卡片复制链接。
    #[serde(default)]
    pub origin_url: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
// rename_all 只作用于变体名（Started->started）；content 内字段必须靠 rename_all_fields
// 才能转成 camelCase。缺失它会让前端 event.data.taskId/fileName/speedBps 全读到 undefined，
// 进而产生「空白 0% 幽灵行」与进度不更新。详见 download_event 序列化回归测试。
#[serde(tag = "event", content = "data", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum DownloadEvent {
    /// 任务刚入池：还没开始探测体积/网络，先让 UI 有可感知的反馈。
    Starting {
        task_id: String,
        file_name: String,
    },
    Started {
        task_id: String,
        file_name: String,
        total: Option<u64>,
    },
    Progress {
        received: u64,
        total: Option<u64>,
        speed_bps: f64,
        eta_secs: Option<u64>,
        percent: f64,
    },
    Verifying {
        progress: f64,
    },
    Done {
        model_id: String,
        path: String,
        sha256: String,
        size_bytes: u64,
        file_name: String,
    },
    Error {
        message: String,
    },
    Cancelled {
        received: u64,
    },
    Paused {
        received: u64,
    },
    Resumed {
        received: u64,
    },
}

/// 任务的实时进度快照。Channel 事件若因前端重挂载/通道滞后丢失，
/// 前端仍可通过 download_active 轮询拿到真实进度，避免界面永远停在 0。
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct LiveProgress {
    received: u64,
    total: Option<u64>,
    speed_bps: f64,
    eta_secs: Option<u64>,
    percent: f64,
    status: String,
}

/// 任务控制信号：暂停 / 取消均通过 Notify 立即唤醒阻塞在 stream 上的下载循环，
/// 避免「点了没反应、要等下一个数据块」的卡顿。 AtomicBool 保存最终状态，
/// Notify 只负责唤醒，两者配合不丢事件。
#[derive(Clone)]
struct DownloadControl {
    cancel: Arc<AtomicBool>,
    pause: Arc<AtomicBool>,
    changed: Arc<Notify>,
}

impl DownloadControl {
    fn new() -> Self {
        Self {
            cancel: Arc::new(AtomicBool::new(false)),
            pause: Arc::new(AtomicBool::new(false)),
            changed: Arc::new(Notify::new()),
        }
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    fn paused(&self) -> bool {
        self.pause.load(Ordering::SeqCst)
    }

    fn request_cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        self.changed.notify_waiters();
    }

    fn request_pause(&self) {
        if !self.cancelled() {
            self.pause.store(true, Ordering::SeqCst);
            self.changed.notify_waiters();
        }
    }

    fn request_resume(&self) {
        if !self.cancelled() {
            self.pause.store(false, Ordering::SeqCst);
            self.changed.notify_waiters();
        }
    }

    /// 暂停后等待恢复或取消。返回 true 表示恢复，false 表示已取消。
    async fn wait_resume(&self) -> bool {
        loop {
            if self.cancelled() {
                return false;
            }
            if !self.paused() {
                return true;
            }
            // 先注册通知再二次检查，避免 notify 落在检查与等待之间导致漏唤醒。
            let notified = self.changed.notified();
            tokio::pin!(notified);
            if !self.paused() || self.cancelled() {
                continue;
            }
            notified.await;
        }
    }
}

struct TaskEntry {
    control: DownloadControl,
    file_name: String,
    /// 去重键：必须包含仓库/URL 来源，仅用 file_name 会把跨仓库同名文件误判为重复，
    /// 导致第二个仓库的下载任务被静默吞掉。
    dedup_key: String,
    progress: Arc<Mutex<LiveProgress>>,
}

/// 由请求构造任务去重键：同一仓库同一文件（含 download_only 区分）才算重复。
fn dedup_key_of(req: &DownloadRequest, file_name: &str) -> String {
    let source = req
        .repo
        .as_deref()
        .map(|repo| format!("{}:{}", req.source.as_deref().unwrap_or("hf"), repo))
        .or_else(|| req.url.as_deref().map(|url| format!("url:{url}")))
        .unwrap_or_else(|| format!("name:{file_name}"));
    let file = req
        .file
        .as_deref()
        .or(req.file_name.as_deref())
        .unwrap_or(file_name);
    format!("{}|{}|{}", source, file, req.download_only)
}

/// 全局下载限速闸门：所有任务（含多分段并发）共享同一份带宽预算，
/// 这样「限速 2 MB/s」不会因为开了 3 个任务变成 6 MB/s。
pub struct RateGate {
    /// 每秒允许的字节数；0 = 不限速。
    bps: AtomicU64,
    /// (窗口起点, 本窗口已放行字节)。
    window: Mutex<(Instant, u64)>,
}

impl RateGate {
    fn new() -> Self {
        Self {
            bps: AtomicU64::new(0),
            window: Mutex::new((Instant::now(), 0)),
        }
    }

    pub fn set_limit_bps(&self, bps: u64) {
        self.bps.store(bps, Ordering::Relaxed);
        if let Ok(mut window) = self.window.lock() {
            *window = (Instant::now(), 0);
        }
    }

    /// 记录本次收到的字节数；超出当前秒预算时短暂让步。
    /// 单次最多睡 0.5s，保证暂停/取消的响应速度不受限速影响。
    pub async fn consume(&self, bytes: u64) {
        let limit = self.bps.load(Ordering::Relaxed);
        if limit == 0 || bytes == 0 {
            return;
        }
        let wait = {
            let Ok(mut window) = self.window.lock() else {
                return;
            };
            let now = Instant::now();
            if now.duration_since(window.0) >= Duration::from_secs(1) {
                window.0 = now;
                window.1 = 0;
            }
            window.1 = window.1.saturating_add(bytes);
            let expected = window.1 as f64 / limit as f64;
            let elapsed = window.0.elapsed().as_secs_f64();
            if expected > elapsed {
                (expected - elapsed).min(0.5)
            } else {
                0.0
            }
        };
        if wait > 0.0 {
            tokio::time::sleep(Duration::from_secs_f64(wait)).await;
        }
    }
}

static RATE_GATE: OnceLock<RateGate> = OnceLock::new();

/// 进程级限速闸门：下载循环无需层层传参即可共享限速配置。
pub fn rate_gate() -> &'static RateGate {
    RATE_GATE.get_or_init(RateGate::new)
}

/// 设置全局限速（字节/秒）；0 表示不限速。保存设置与启动时各调用一次。
pub fn set_rate_limit_bps(bps: u64) {
    rate_gate().set_limit_bps(bps);
}

/// 下载池：任务暂停/取消、并发闸门、任务名索引。
pub struct DownloadPool {
    tasks: Mutex<HashMap<String, TaskEntry>>,
    sem: Arc<Semaphore>,
    /// 当前生效的并发数（与信号量的总许可一致）。
    concurrency: AtomicUsize,
    /// 降并发时「预留」的许可：先占住，等下次升并发再归还，避免立即抬升。
    held: Arc<tokio::sync::Mutex<Vec<OwnedSemaphorePermit>>>,
}

impl DownloadPool {
    pub fn new() -> Self {
        Self {
            tasks: Mutex::new(HashMap::new()),
            sem: Arc::new(Semaphore::new(DOWNLOAD_CONCURRENCY)),
            concurrency: AtomicUsize::new(DOWNLOAD_CONCURRENCY),
            held: Arc::new(tokio::sync::Mutex::new(Vec::new())),
        }
    }

    /// 调整同时进行的下载任务数（1-8）。运行中的任务不受影响，新任务按新额度排队。
    pub fn set_concurrency(&self, permits: usize) {
        let permits = permits.clamp(1, 8);
        let previous = self.concurrency.swap(permits, Ordering::SeqCst);
        if permits == previous {
            return;
        }
        let sem = self.sem.clone();
        let held = self.held.clone();
        if permits > previous {
            let extra = permits - previous;
            tokio::spawn(async move {
                // 优先归还此前为降并发预留的许可，再为主线补发新增部分。
                let mut guard = held.lock().await;
                let returnable = guard.len().min(extra);
                guard.drain(..returnable);
                drop(guard);
                if extra > returnable {
                    sem.add_permits(extra - returnable);
                }
            });
        } else {
            let surplus = previous - permits;
            tokio::spawn(async move {
                // 逐个回收：任务结束时自然会释放，无需打断正在下载的文件。
                for _ in 0..surplus {
                    if let Ok(permit) = sem.clone().acquire_owned().await {
                        held.lock().await.push(permit);
                    }
                }
            });
        }
    }

    pub fn cancel(&self, task_id: &str) -> bool {
        if let Ok(tasks) = self.tasks.lock() {
            if let Some(entry) = tasks.get(task_id) {
                entry.control.request_cancel();
                return true;
            }
        }
        false
    }

    /// 暂停单个任务。仅下载/校验中的任务可暂停。
    pub fn pause(&self, task_id: &str) -> bool {
        if let Ok(tasks) = self.tasks.lock() {
            if let Some(entry) = tasks.get(task_id) {
                entry.control.request_pause();
                return true;
            }
        }
        false
    }

    /// 恢复单个任务。
    pub fn resume(&self, task_id: &str) -> bool {
        if let Ok(tasks) = self.tasks.lock() {
            if let Some(entry) = tasks.get(task_id) {
                entry.control.request_resume();
                return true;
            }
        }
        false
    }

    pub fn cancel_all(&self) {
        if let Ok(tasks) = self.tasks.lock() {
            for entry in tasks.values() {
                entry.control.request_cancel();
            }
        }
    }

    /// 等待任务彻底退出下载池（spawn 收尾时会把自己从表里摘掉）。
    /// 删除任务前必须等它退出，否则下载循环会在文件删完之后继续把字节写回去。
    pub async fn wait_gone(&self, task_id: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            let present = self
                .tasks
                .lock()
                .map(|tasks| tasks.contains_key(task_id))
                .unwrap_or(false);
            if !present {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    pub fn active(&self) -> Vec<serde_json::Value> {
        self.tasks
            .lock()
            .map(|tasks| {
                tasks
                    .iter()
                    .map(|(id, entry)| {
                        let p = entry.progress.lock().map(|p| p.clone()).unwrap_or_default();
                        serde_json::json!({
                            "taskId": id,
                            "fileName": entry.file_name,
                            "received": p.received,
                            "total": p.total,
                            "speedBps": p.speed_bps,
                            "etaSecs": p.eta_secs,
                            "percent": p.percent,
                            "status": p.status,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn start(
        self: &Arc<Self>,
        http: reqwest::Client,
        db: Db,
        models_dir: PathBuf,
        req: DownloadRequest,
        channel: Channel<DownloadEvent>,
    ) -> AppResult<String> {
        let task_id = uuid::Uuid::new_v4().to_string();
        let file_name = requested_file_name(&req)?;
        let dedup_key = dedup_key_of(&req, &file_name);
        let control = DownloadControl::new();
        let progress = Arc::new(Mutex::new(LiveProgress {
            status: "starting".to_string(),
            ..LiveProgress::default()
        }));
        {
            let mut tasks = self
                .tasks
                .lock()
                .map_err(|_| AppError::Download("下载池锁已中毒".into()))?;
            // 已取消的旧任务可能在 spawn 收尾前仍留在表里（cancel 只置标志，
            // 移除在 spawn 末尾）。若此时去重命中它，重试会拿不到任何 Progress/Done
            // 事件而静默失效。发现已取消的同键任务就剔除，走新建路径。
            let stale = tasks
                .iter()
                .find(|(_, entry)| entry.dedup_key == dedup_key && entry.control.cancelled())
                .map(|(id, _)| id.clone());
            if let Some(stale_id) = stale {
                tasks.remove(&stale_id);
            }
            if let Some((existing_id, _)) = tasks.iter().find(|(_, entry)| entry.dedup_key == dedup_key) {
                // 同一文件重复点击也要给反馈，否则用户会以为按钮没反应。
                emit(
                    &channel,
                    DownloadEvent::Starting {
                        task_id: existing_id.clone(),
                        file_name: file_name.clone(),
                    },
                );
                return Ok(existing_id.clone());
            }
            tasks.insert(
                task_id.clone(),
                TaskEntry {
                    control: control.clone(),
                    file_name: file_name.clone(),
                    dedup_key,
                    progress: progress.clone(),
                },
            );
        }
        // 真实下载可能先花若干秒探测文件大小（bundle 尤其明显），
        // 在 spawn 之前立刻推送，UI 能马上显示「准备中」与进度行。
        emit(
            &channel,
            DownloadEvent::Starting {
                task_id: task_id.clone(),
                file_name: file_name.clone(),
            },
        );

        let pool = self.clone();
        let id = task_id.clone();
        let live_for_task = progress.clone();
        tokio::spawn(async move {
            let permit = pool.sem.clone().acquire_owned().await;
            if permit.is_err() {
                record_live(Some(&live_for_task), 0, None, 0.0, None, 0.0, "error");
                emit(
                    &channel,
                    DownloadEvent::Error {
                        message: "下载队列已关闭".into(),
                    },
                );
                return;
            }
            // 暂停/恢复在 fetch 层就地消化（.part 保留 + Range 续传）。
            // 这里的循环只兜底处理「暂停发生在文件间隙」等边缘情况下返回的 Paused。
            let result = loop {
                let attempt = run_download(
                    &http, &db, &models_dir, &req, &file_name, &id, &control, &channel,
                    &live_for_task,
                ).await;
                match attempt {
                    Err(AppError::Paused) => {
                        if control.wait_resume().await {
                            emit(&channel, DownloadEvent::Resumed {
                                received: live_for_task.lock().map(|p| p.received).unwrap_or(0),
                            });
                            continue;
                        }
                        break Err(AppError::Cancelled);
                    }
                    other => break other,
                }
            };
            if let Err(err) = &result {
                if matches!(err, AppError::Cancelled) {
                    record_live(Some(&live_for_task), 0, None, 0.0, None, 0.0, "cancelled");
                } else if !matches!(err, AppError::Paused) {
                    record_live(Some(&live_for_task), 0, None, 0.0, None, 0.0, "error");
                    emit(
                        &channel,
                        DownloadEvent::Error {
                            message: err.message(),
                        },
                    );
                }
            }
            if let Ok(mut tasks) = pool.tasks.lock() {
                tasks.remove(&id);
            }
        });
        Ok(task_id)
    }
}

/// 单文件主权重（GGUF）的落盘目录：每个模型独立成一个文件夹。
///
/// 只对「主模型权重」生效：mmproj / MTP 等附属权重必须留在主模型同目录，
/// 单独成目录会被扫描器当成孤立文件、也无法再被自动配对。
/// 「仅下载」模式与旧版平铺文件返回 None，由调用方回退到根目录。
pub fn single_file_dir(root: &Path, file_name: &str, download_only: bool) -> Option<PathBuf> {
    if download_only {
        return None;
    }
    let lower = file_name.to_ascii_lowercase();
    if !lower.ends_with(".gguf")
        || scanner::is_mmproj_name(file_name)
        || crate::engine::compat::is_special_weight(file_name)
    {
        return None;
    }
    let stem = &file_name[..file_name.len() - ".gguf".len()];
    if stem.trim().is_empty() {
        return None;
    }
    Some(root.join(crate::infra::fsutil::safe_file_name(stem)))
}

/// 单文件任务的实际工作目录：新布局在独立子目录，旧布局/仅下载在根目录。
/// 目录尚不存在时回退根目录，保证失败/取消的任务也能定位残留文件。
pub fn single_file_work_dir(root: &Path, file_name: &str) -> PathBuf {
    match single_file_dir(root, file_name, false) {
        Some(dir) if dir.is_dir() => dir,
        _ => root.to_path_buf(),
    }
}

fn requested_file_name(req: &DownloadRequest) -> AppResult<String> {    // 多文件 bundle：优先使用显式目录名（GGUF 模型包用主模型名），
    // 否则以仓库最后一段作为目录名。
    if req.files.as_ref().is_some_and(|files| !files.is_empty()) {
        if let Some(name) = req.bundle_name.as_deref().filter(|name| !name.trim().is_empty()) {
            return Ok(safe_file_name(name));
        }
        if let Some(repo) = req.repo.as_deref() {
            let name = repo.trim_end_matches('/').rsplit('/').next().unwrap_or(repo);
            return Ok(safe_file_name(name));
        }
    }
    let candidate = req
        .file_name
        .clone()
        .or_else(|| req.file.clone())
        .or_else(|| {
            req.url
                .as_deref()
                .map(|u| u.trim_end_matches('/'))
                .and_then(|u| u.split('?').next())
                .and_then(|u| u.rsplit('/').next())
                .map(|s| {
                    urlencoding::decode(s)
                        .map(|cow| cow.into_owned())
                        .unwrap_or_else(|_| s.to_string())
                })
                .map(|s| s.rsplit('/').next().unwrap_or(&s).to_string())
        })
        .ok_or_else(|| AppError::Download("缺少文件名".into()))?;
    Ok(safe_file_name(&candidate))
}

fn encode_path_segments(path: &str) -> String {
    path.split('/')
        .map(|seg| urlencoding::encode(seg).into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

fn build_endpoints(req: &DownloadRequest) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(url) = req.url.as_ref().filter(|u| !u.trim().is_empty()) {
        out.push(url.trim().to_string());
        return out;
    }
    let (Some(repo), Some(file)) = (req.repo.as_ref(), req.file.as_ref()) else {
        return out;
    };
    let repo = repo.trim().trim_matches('/');
    let file = file.trim().trim_start_matches('/');
    let encoded_file = encode_path_segments(file);
    let is_ms = req.source.as_deref() == Some("modelscope");

    if is_ms {
        // ModelScope 文件页 URL 是 HTML；必须转成 resolve 直链才是原始权重。
        let revision = req.revision.as_deref().unwrap_or("master");
        let encoded_repo = repo
            .split('/')
            .map(|seg| urlencoding::encode(seg).into_owned())
            .collect::<Vec<_>>()
            .join("/");
        // 用户在网络设置里改过 ModelScope 站点地址时，下载直链一并跟随。
        out.push(format!(
            "{}/{encoded_repo}/resolve/{}/{}",
            crate::engine::catalog::ms_web_root(),
            urlencoding::encode(revision),
            encoded_file
        ));
        return out;
    }

    let revision = req.revision.as_deref().unwrap_or("main");
    let primary = format!("{HF_ENDPOINT}/{repo}/resolve/{revision}/{encoded_file}");
    let mirror = format!("{HF_MIRROR_ENDPOINT}/{repo}/resolve/{revision}/{encoded_file}");
    if req.prefer_mirror {
        out.push(mirror);
        out.push(primary);
    } else {
        out.push(primary);
        out.push(mirror);
    }
    out
}

#[cfg(test)]
mod endpoint_tests {
    use super::*;

    fn req(source: Option<&str>, revision: Option<&str>) -> DownloadRequest {
        DownloadRequest {
            repo: Some("owner/name".into()),
            file: Some("sub/dir/model Q4.gguf".into()),
            url: None,
            file_name: None,
            expected_sha256: None,
            prefer_mirror: false,
            source: source.map(str::to_string),
            revision: revision.map(str::to_string),
            files: None,
            bundle_name: None,
            expected_sha256_by_file: None,
            download_only: false,
            overwrite_existing: false,
            origin_url: None,
        }
    }

    #[test]
    fn builds_hf_resolve_with_revision() {
        let endpoints = build_endpoints(&req(None, Some("dev")));
        assert!(endpoints[0].contains("/resolve/dev/sub/dir/model%20Q4.gguf"));
        assert!(endpoints[1].contains("hf-mirror.com"));
    }

    #[test]
    fn builds_modelscope_resolve_url() {
        let endpoints = build_endpoints(&req(Some("modelscope"), None));
        assert_eq!(endpoints.len(), 1);
        assert_eq!(
            endpoints[0],
            "https://www.modelscope.cn/models/owner/name/resolve/master/sub/dir/model%20Q4.gguf"
        );
    }

    /// bundle 进度：第二个文件从 offset=100 开始，写 400 字节，
    /// 全局 received 应为 500，total 用 grand_total=1000，percent=50%，
    /// 而不是本文件的 400/400=100% 或 total=None 的 0%。
    #[test]
    fn bundle_progress_is_global_and_monotonic() {
        let (received, total, _speed, _eta, percent) =
            progress_values(400, Some(400), 1.0, 0, 100, Some(1000));
        assert_eq!(received, 500);
        assert_eq!(total, Some(1000));
        assert!((percent - 50.0).abs() < 0.001);
    }

    /// 小文件瞬间下完（config.json）后，进度不能用 grand_total=None 退化成 0。
    /// 全局 total 存在时即使本文件 total=None 也必须有正确百分比。
    #[test]
    fn bundle_small_file_keeps_grand_total() {
        let (received, total, _speed, _eta, percent) =
            progress_values(3700, None, 0.5, 0, 0, Some(5_000_000));
        assert_eq!(received, 3700);
        assert_eq!(total, Some(5_000_000));
        assert!(percent > 0.0 && percent < 1.0);
    }

    /// 无全局上下文时退化为单文件口径，兼容单文件下载。
    #[test]
    fn single_file_progress_degrades_to_local() {
        let (received, total, _speed, _eta, percent) =
            progress_values(50, Some(100), 1.0, 0, 0, None);
        assert_eq!(received, 50);
        assert_eq!(total, Some(100));
        assert!((percent - 50.0).abs() < 0.001);
    }

    /// received 不应超过 grand_total（探测偏差保护）。
    #[test]
    fn bundle_progress_clamps_to_total() {
        let (received, _total, _speed, _eta, percent) =
            progress_values(1200, Some(1000), 1.0, 0, 0, Some(1000));
        assert_eq!(received, 1000);
        assert!((percent - 100.0).abs() < 0.001);
    }
}

#[cfg(test)]
mod control_tests {
    use super::*;

    #[test]
    fn pause_resume_toggles_state() {
        let control = DownloadControl::new();
        assert!(!control.paused());
        control.request_pause();
        assert!(control.paused());
        assert!(!control.cancelled());
        control.request_resume();
        assert!(!control.paused());
    }

    #[test]
    fn cancel_wins_over_pause() {
        let control = DownloadControl::new();
        control.request_cancel();
        // 已取消后再请求暂停/恢复，都不能撤销取消状态。
        control.request_pause();
        control.request_resume();
        assert!(control.cancelled());
        assert!(!control.paused());
    }

    #[tokio::test]
    async fn wait_resume_wakes_on_resume() {
        let control = DownloadControl::new();
        control.request_pause();
        let watcher = control.clone();
        let handle = tokio::spawn(async move { watcher.wait_resume().await });
        tokio::task::yield_now().await;
        control.request_resume();
        let resumed = tokio::time::timeout(Duration::from_secs(1), handle)
            .await
            .expect("wait_resume 应在超时前被唤醒")
            .expect("任务不应 panic");
        assert!(resumed, "恢复后 wait_resume 应返回 true");
    }

    #[tokio::test]
    async fn wait_resume_wakes_on_cancel() {
        let control = DownloadControl::new();
        control.request_pause();
        let watcher = control.clone();
        let handle = tokio::spawn(async move { watcher.wait_resume().await });
        tokio::task::yield_now().await;
        control.request_cancel();
        let resumed = tokio::time::timeout(Duration::from_secs(1), handle)
            .await
            .expect("wait_resume 应在超时前被唤醒")
            .expect("任务不应 panic");
        assert!(!resumed, "取消后 wait_resume 应返回 false");
    }
}

#[cfg(test)]
mod segment_tests {
    use super::*;

    fn assert_contiguous(total: u64, max_segments: usize) {
        let ranges = segment_ranges(total, max_segments);
        assert!(!ranges.is_empty(), "区间不应为空");
        assert_eq!(ranges[0].0, 0, "首段应从 0 开始");
        assert_eq!(ranges.last().unwrap().1, total - 1, "末段应覆盖到 total-1");
        for pair in ranges.windows(2) {
            assert_eq!(pair[0].1 + 1, pair[1].0, "相邻段必须无缝无重叠");
        }
        let sum: u64 = ranges.iter().map(|(s, e)| e - s + 1).sum();
        assert_eq!(sum, total, "各段长度之和应等于 total");
    }

    #[test]
    fn splits_evenly() {
        let ranges = segment_ranges(800, 8);
        assert_eq!(ranges.len(), 8);
        assert_eq!(ranges[0], (0, 99));
        assert_eq!(ranges[7], (700, 799));
        assert_contiguous(800, 8);
    }

    #[test]
    fn distributes_remainder() {
        let ranges = segment_ranges(10, 3);
        assert_eq!(ranges.len(), 3);
        assert_eq!(ranges[0].1 - ranges[0].0 + 1, 4);
        assert_eq!(ranges[1].1 - ranges[1].0 + 1, 3);
        assert_eq!(ranges[2].1 - ranges[2].0 + 1, 3);
        assert_contiguous(10, 3);
    }

    #[test]
    fn caps_segments_by_total() {
        // total=3 但请求 8 段：实际只应切 3 段（每段 1 字节）。
        let ranges = segment_ranges(3, 8);
        assert_eq!(ranges.len(), 3);
        assert_contiguous(3, 8);
    }

    #[test]
    fn single_byte_and_large_file() {
        assert_eq!(segment_ranges(1, 8), vec![(0, 0)]);
        assert_contiguous(940_000_000, DOWNLOAD_SEGMENTS);
    }

    #[test]
    fn adaptive_segments_scales_by_size_and_stays_within_cleanup_cap() {
        // 常规文件保持 8 段；超大文件提升到 12 段；两者都不超过清理上限。
        assert_eq!(adaptive_segments(100 * 1024 * 1024), DOWNLOAD_SEGMENTS);
        assert_eq!(adaptive_segments(DOWNLOAD_LARGE_FILE_BYTES), DOWNLOAD_SEGMENTS_LARGE);
        assert!(adaptive_segments(9 * 1024 * 1024 * 1024) <= DOWNLOAD_SEGMENTS_MAX);
        // 自适应分段后区间仍无缝覆盖。
        assert_contiguous(6 * 1024 * 1024 * 1024, adaptive_segments(6 * 1024 * 1024 * 1024));
    }

    #[test]
    fn segment_path_is_distinct() {
        let part = Path::new("/m/model.gguf.part");
        let a = segment_path(part, 0);
        let b = segment_path(part, 1);
        assert_ne!(a, b);
        assert_eq!(a, PathBuf::from("/m/model.gguf.part.seg0"));
    }

    /// 端到端：用支持 Range 的迷你 HTTP 服务器分段下载一个 40MB 文件，
    /// 验证拼接后的字节完全一致（覆盖段边界、乱序完成、进度汇总）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn segmented_download_assembles_exact_bytes() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        const TOTAL: usize = 40 * 1024 * 1024 + 123; // 非整段，验证余数
        let payload: Vec<u8> = (0..TOTAL).map(|i| (i % 251) as u8).collect();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_payload = payload.clone();
        let server = tokio::spawn(async move {
            loop {
                let (mut socket, _) = match listener.accept().await {
                    Ok(v) => v,
                    Err(_) => break,
                };
                let data = server_payload.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&buf[..n]);
                    let range = request
                        .lines()
                        .find_map(|l| {
                            let l = l.to_ascii_lowercase();
                            l.strip_prefix("range: bytes=").map(|v| v.trim().to_string())
                        });
                    let (start, end) = if let Some(r) = range {
                        let mut parts = r.trim_end_matches(|c: char| !c.is_ascii_digit()).splitn(2, '-');
                        let s: usize = parts.next().unwrap_or("0").parse().unwrap_or(0);
                        let e: usize = parts.next().unwrap_or("").parse().unwrap_or(data.len() - 1);
                        (s, e.min(data.len() - 1))
                    } else {
                        (0, data.len() - 1)
                    };
                    let body = &data[start..=end];
                    let header = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Type: application/octet-stream\r\nContent-Range: bytes {}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        start, end, data.len(), body.len()
                    );
                    let _ = socket.write_all(header.as_bytes()).await;
                    let _ = socket.write_all(body).await;
                    let _ = socket.flush().await;
                });
            }
        });

        let temp = std::env::temp_dir().join(format!("foru-seg-test-{}", uuid::Uuid::new_v4()));
        let _ = tokio::fs::create_dir_all(&temp).await;
        let part = temp.join("model.gguf.part");
        let url = format!("http://{addr}/model.gguf");
        // 测试必须直连本机迷你服务器：macOS 系统代理（默认 127.0.0.1:1082）的例外列表
        // 只含 localhost 不含 127.0.0.1，走代理会随机收到 503 导致测试假失败。
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let control = DownloadControl::new();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let channel = Channel::new(move |_event| {
            let _ = tx.send(());
            Ok(())
        });

        let result = fetch_segmented(
            &http, &url, &part, TOTAL as u64, &control, &channel,
            &Mutex::new(LiveProgress::default()), 0, None,
        )
        .await;
        assert!(result.is_ok(), "分段下载应成功：{:?}", result.err());
        let assembled = tokio::fs::read(&part).await.unwrap();
        assert_eq!(assembled.len(), TOTAL, "拼接长度应一致");
        assert_eq!(assembled, payload, "拼接内容应逐字节一致");

        server.abort();
        let _ = tokio::fs::remove_dir_all(&temp).await;
    }

    /// 取消必须即时唤醒所有分段（不能卡在 stream.next() 等下一个数据块）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn segmented_download_cancel_is_immediate() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        const TOTAL: u64 = 64 * 1024 * 1024;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            loop {
                let (mut socket, _) = match listener.accept().await {
                    Ok(v) => v,
                    Err(_) => break,
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let _ = socket.read(&mut buf).await;
                    let header = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Type: application/octet-stream\r\nContent-Range: bytes 0-0/{TOTAL}\r\nConnection: close\r\n\r\n"
                    );
                    let _ = socket.write_all(header.as_bytes()).await;
                    // 只发 1 字节就让连接保持打开，强制下载端阻塞在 stream 上。
                    // 不能带 Content-Length：带了就等于告诉客户端 body 已结束，
                    // 客户端会立刻结束本轮并重新发 Range 请求，形成「每秒几千次
                    // 重连」的循环——既测不到「卡在 stream 上等数据」，
                    // 又会把本机临时端口池打满，导致其它分段测试随机失败。
                    let _ = socket.write_all(&[0u8]).await;
                    tokio::time::sleep(Duration::from_secs(30)).await;
                });
            }
        });

        let temp = std::env::temp_dir().join(format!("foru-seg-cancel-{}", uuid::Uuid::new_v4()));
        let _ = tokio::fs::create_dir_all(&temp).await;
        let part = temp.join("model.gguf.part");
        let url = format!("http://{addr}/model.gguf");
        // 测试必须直连本机迷你服务器：macOS 系统代理（默认 127.0.0.1:1082）的例外列表
        // 只含 localhost 不含 127.0.0.1，走代理会随机收到 503 导致测试假失败。
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let control = DownloadControl::new();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let channel = Channel::new(move |_event| {
            let _ = tx.send(());
            Ok(())
        });
        let live = Arc::new(Mutex::new(LiveProgress::default()));
        let download = tokio::spawn({
            let control = control.clone();
            let live = live.clone();
            async move { fetch_segmented(&http, &url, &part, TOTAL, &control, &channel, &live, 0, None).await }
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        control.request_cancel();
        let result = tokio::time::timeout(Duration::from_secs(2), download)
            .await
            .expect("取消应在 2 秒内唤醒所有分段")
            .expect("任务不应 panic");
        assert!(matches!(result, Err(AppError::Cancelled)), "取消后应返回 Cancelled：{:?}", result);

        server.abort();
        let _ = tokio::fs::remove_dir_all(&temp).await;
    }

    /// 取消时写缓冲必须落盘。
    /// 服务端每段只发 100KB（< DOWNLOAD_CHUNK_BYTES=1MB），数据全程留在写缓冲里；
    /// 如果取消路径不 flush，段文件就会停在 0 字节：
    /// ① 断点续传会以为这段没下过而重下；② 段文件字节数与已收字节对不上。
    /// 这里断言取消后段文件长度 == 服务端实际发出的字节数，即缓冲确实被刷了下去。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn segmented_cancel_flushes_pending_write_buffer() {
        use std::sync::atomic::AtomicUsize;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        const TOTAL: u64 = 64 * 1024 * 1024;
        const PER_SEG: usize = 100 * 1024;
        assert!(
            PER_SEG < DOWNLOAD_CHUNK_BYTES,
            "本测试的前提是数据全部留在写缓冲里，未触发按量落盘"
        );

        let seg_count = segment_ranges(TOTAL, adaptive_segments(TOTAL)).len();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let served = Arc::new(AtomicUsize::new(0));
        let served_c = served.clone();
        let server = tokio::spawn(async move {
            loop {
                let (mut socket, _) = match listener.accept().await {
                    Ok(v) => v,
                    Err(_) => break,
                };
                let served_c = served_c.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let _ = socket.read(&mut buf).await;
                    // 故意不给 Content-Length：body 以连接关闭为界。
                    // 服务端发完就挂着不断开，客户端会一直等在 stream.next() 上，
                    // 取消必须能立刻唤醒它。
                    let header = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Type: application/octet-stream\r\nContent-Range: bytes 0-0/{TOTAL}\r\nConnection: close\r\n\r\n"
                    );
                    let _ = socket.write_all(header.as_bytes()).await;
                    let _ = socket.write_all(&vec![7u8; PER_SEG]).await;
                    let _ = socket.flush().await;
                    served_c.fetch_add(1, Ordering::Relaxed);
                    tokio::time::sleep(Duration::from_secs(30)).await;
                });
            }
        });

        let temp = std::env::temp_dir().join(format!("foru-seg-cancel-flush-{}", uuid::Uuid::new_v4()));
        let _ = tokio::fs::create_dir_all(&temp).await;
        let part = temp.join("model.gguf.part");
        let url = format!("http://{addr}/model.gguf");
        // 测试必须直连本机迷你服务器：macOS 系统代理（默认 127.0.0.1:1082）的例外列表
        // 只含 localhost 不含 127.0.0.1，走代理会随机收到 503 导致测试假失败。
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let control = DownloadControl::new();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let channel = Channel::new(move |_event| {
            let _ = tx.send(());
            Ok(())
        });
        let live = Arc::new(Mutex::new(LiveProgress::default()));
        let download = tokio::spawn({
            let control = control.clone();
            let live = live.clone();
            let part = part.clone();
            async move { fetch_segmented(&http, &url, &part, TOTAL, &control, &channel, &live, 0, None).await }
        });

        // 等所有段都把数据发出去，再留时间让客户端把数据读进写缓冲。
        let deadline = Instant::now() + Duration::from_secs(10);
        while served.load(Ordering::Relaxed) < seg_count && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            served.load(Ordering::Relaxed),
            seg_count,
            "所有段都应已收到数据"
        );
        // 客户端此时已把 100KB 收进写缓冲并阻塞在 stream.next() 上。
        tokio::time::sleep(Duration::from_millis(400)).await;

        control.request_cancel();
        let result = tokio::time::timeout(Duration::from_secs(5), download)
            .await
            .expect("取消应在 5 秒内唤醒所有分段")
            .expect("任务不应 panic");
        assert!(matches!(result, Err(AppError::Cancelled)), "取消后应返回 Cancelled：{:?}", result);

        // 关键断言：缓冲里的字节在取消时必须落到段文件里。
        let mut on_disk = 0u64;
        for i in 0..seg_count {
            let len = file_len(&segment_path(&part, i)).await;
            assert_eq!(len, PER_SEG as u64, "段 {} 的写缓冲应在取消时落盘", i);
            on_disk += len;
        }
        assert_eq!(on_disk, (PER_SEG * seg_count) as u64);
        // 取消时不得留下拼接产物：拼接只发生在全部段完成之后。
        assert_eq!(file_len(&part).await, 0, "未完成时不应产生 part 文件");

        server.abort();
        let _ = tokio::fs::remove_dir_all(&temp).await;
    }

    /// 断点续传：已完整下载的段不能被重新下载；
    /// 「只下了一半」的段必须从断点处继续追加，不能从头重下（否则字节会错位）。
    /// 这条路径直接覆盖写缓冲改动最容易踩的坑：flush 时机不对会让
    /// file_len() 读到的续传起点算错。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn segmented_download_resumes_from_existing_segment_files() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        const TOTAL: usize = 64 * 1024 * 1024;
        let payload: Vec<u8> = (0..TOTAL).map(|i| (i % 251) as u8).collect();
        let ranges = segment_ranges(TOTAL as u64, adaptive_segments(TOTAL as u64));
        let seg_count = ranges.len();
        assert!(seg_count >= 4, "测试需要至少 4 段");

        // 记录服务端收到的 Range 请求，用来断言「已下载的区间没有重下」。
        let requested: Arc<Mutex<Vec<(u64, u64)>>> = Arc::new(Mutex::new(Vec::new()));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_payload = Arc::new(payload.clone());
        let requested_c = requested.clone();
        let server = tokio::spawn(async move {
            loop {
                let (mut socket, _) = match listener.accept().await {
                    Ok(v) => v,
                    Err(_) => break,
                };
                let data = server_payload.clone();
                let requested = requested_c.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&buf[..n]);
                    let range = request.lines().find_map(|l| {
                        let l = l.to_ascii_lowercase();
                        l.strip_prefix("range: bytes=").map(|v| v.trim().to_string())
                    });
                    let (start, end) = if let Some(r) = range {
                        let mut parts = r.trim_end_matches(|c: char| !c.is_ascii_digit()).splitn(2, '-');
                        let s: usize = parts.next().unwrap_or("0").parse().unwrap_or(0);
                        let e: usize = parts.next().unwrap_or("").parse().unwrap_or(data.len() - 1);
                        (s, e.min(data.len() - 1))
                    } else {
                        (0, data.len() - 1)
                    };
                    requested.lock().unwrap().push((start as u64, end as u64));
                    let body = &data[start..=end];
                    let header = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Type: application/octet-stream\r\nContent-Range: bytes {}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        start, end, data.len(), body.len()
                    );
                    let _ = socket.write_all(header.as_bytes()).await;
                    let _ = socket.write_all(body).await;
                    let _ = socket.flush().await;
                });
            }
        });

        let temp = std::env::temp_dir().join(format!("foru-seg-resume-{}", uuid::Uuid::new_v4()));
        let _ = tokio::fs::create_dir_all(&temp).await;
        let part = temp.join("model.gguf.part");

        // 预置段文件：seg0、seg1 完整；seg2 只有前半截。
        let partial_have = (ranges[2].1 - ranges[2].0 + 1) / 2;
        for i in 0..seg_count {
            let (s, e) = ranges[i];
            let seg_p = segment_path(&part, i);
            if i < 2 {
                tokio::fs::write(&seg_p, &payload[s as usize..=e as usize]).await.unwrap();
            } else if i == 2 {
                tokio::fs::write(&seg_p, &payload[s as usize..=(s + partial_have - 1) as usize])
                    .await
                    .unwrap();
            }
        }
        // 段元数据必须与本次 total 一致，否则残留段会被整体作废。
        tokio::fs::write(segment_meta_path(&part), TOTAL.to_string()).await.unwrap();
        let complete_until = ranges[1].1;

        let url = format!("http://{addr}/model.gguf");
        // 测试必须直连本机迷你服务器：macOS 系统代理（默认 127.0.0.1:1082）的例外列表
        // 只含 localhost 不含 127.0.0.1，走代理会随机收到 503 导致测试假失败。
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let control = DownloadControl::new();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let channel = Channel::new(move |_event| {
            let _ = tx.send(());
            Ok(())
        });
        let result = fetch_segmented(
            &http, &url, &part, TOTAL as u64, &control, &channel,
            &Mutex::new(LiveProgress::default()), 0, None,
        )
        .await;
        assert!(result.is_ok(), "断点续传应成功：{:?}", result.err());

        let assembled = tokio::fs::read(&part).await.unwrap();
        assert_eq!(assembled.len(), TOTAL, "拼接长度应一致");
        assert_eq!(assembled, payload, "断点续传后拼接内容应逐字节一致");

        // 已完整下载的区间不能被重新请求（否则白白重下，断点续传失去意义）。
        let reqs = requested.lock().unwrap().clone();
        for (s, _e) in &reqs {
            assert!(
                *s > complete_until,
                "已完整下载的区间被重新请求：{:?}",
                reqs
            );
        }
        // 半截段必须从断点继续，而不是从头重下。
        assert!(
            reqs.iter().any(|(s, _)| *s == ranges[2].0 + partial_have),
            "半截段应从断点处续传（起点 {}），实际请求：{:?}",
            ranges[2].0 + partial_have,
            reqs
        );
        // 拼接成功后段文件应被清理。
        for i in 0..seg_count {
            assert_eq!(file_len(&segment_path(&part, i)).await, 0, "段文件应被清理");
        }

        server.abort();
        let _ = tokio::fs::remove_dir_all(&temp).await;
    }

    /// 段元数据与本次 total 不一致（换源 / 远端文件更新）时，残留段必须整体作废：
    /// 否则旧段的字节会被当成新区间的一部分续传，拼接出静默损坏的文件。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn segmented_download_discards_segments_when_total_changed() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        const TOTAL: usize = 32 * 1024 * 1024;
        let payload: Vec<u8> = (0..TOTAL).map(|i| (i % 251) as u8).collect();
        let ranges = segment_ranges(TOTAL as u64, adaptive_segments(TOTAL as u64));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_payload = Arc::new(payload.clone());
        let server = tokio::spawn(async move {
            loop {
                let (mut socket, _) = match listener.accept().await {
                    Ok(v) => v,
                    Err(_) => break,
                };
                let data = server_payload.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&buf[..n]);
                    let range = request.lines().find_map(|l| {
                        let l = l.to_ascii_lowercase();
                        l.strip_prefix("range: bytes=").map(|v| v.trim().to_string())
                    });
                    let (start, end) = if let Some(r) = range {
                        let mut parts = r.trim_end_matches(|c: char| !c.is_ascii_digit()).splitn(2, '-');
                        let s: usize = parts.next().unwrap_or("0").parse().unwrap_or(0);
                        let e: usize = parts.next().unwrap_or("").parse().unwrap_or(data.len() - 1);
                        (s, e.min(data.len() - 1))
                    } else {
                        (0, data.len() - 1)
                    };
                    let body = &data[start..=end];
                    let header = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Type: application/octet-stream\r\nContent-Range: bytes {}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        start, end, data.len(), body.len()
                    );
                    let _ = socket.write_all(header.as_bytes()).await;
                    let _ = socket.write_all(body).await;
                    let _ = socket.flush().await;
                });
            }
        });

        let temp = std::env::temp_dir().join(format!("foru-seg-total-{}", uuid::Uuid::new_v4()));
        let _ = tokio::fs::create_dir_all(&temp).await;
        let part = temp.join("model.gguf.part");

        // 预置「上一次 total 完全不同」的脏段：内容是垃圾字节，长度刚好等于新段长。
        let (s0, e0) = ranges[0];
        tokio::fs::write(
            segment_path(&part, 0),
            vec![0xAAu8; (e0 - s0 + 1) as usize],
        )
        .await
        .unwrap();
        tokio::fs::write(segment_meta_path(&part), (TOTAL as u64 / 2).to_string())
            .await
            .unwrap();

        let url = format!("http://{addr}/model.gguf");
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let control = DownloadControl::new();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let channel = Channel::new(move |_event| {
            let _ = tx.send(());
            Ok(())
        });
        let result = fetch_segmented(
            &http, &url, &part, TOTAL as u64, &control, &channel,
            &Mutex::new(LiveProgress::default()), 0, None,
        )
        .await;
        assert!(result.is_ok(), "分段下载应成功：{:?}", result.err());
        let assembled = tokio::fs::read(&part).await.unwrap();
        assert_eq!(assembled, payload, "total 变化后必须丢弃旧段，否则字节错位");

        server.abort();
        let _ = tokio::fs::remove_dir_all(&temp).await;
    }

    /// 升级前留下的断点没有 `.src` 记录：必须保留已下字节，只补写记录，
    /// 否则用户点一次「继续下载」就要重下几 GB。
    #[tokio::test]
    async fn resume_source_keeps_legacy_breakpoint_without_record() {
        let temp = std::env::temp_dir().join(format!("foru-src-legacy-{}", uuid::Uuid::new_v4()));
        let _ = tokio::fs::create_dir_all(&temp).await;
        let part = temp.join("model.gguf.part");
        tokio::fs::write(&part, b"legacy-bytes").await.unwrap();
        tokio::fs::write(segment_path(&part, 0), b"legacy-seg").await.unwrap();

        ensure_resume_source(&part, "hf:owner/repo|model.gguf|false").await.unwrap();

        assert_eq!(tokio::fs::read(&part).await.unwrap(), b"legacy-bytes");
        assert!(segment_path(&part, 0).is_file());
        assert_eq!(
            tokio::fs::read_to_string(part_source_path(&part)).await.unwrap(),
            "hf:owner/repo|model.gguf|false"
        );
        let _ = tokio::fs::remove_dir_all(&temp).await;
    }

    /// 同一文件名换了来源：旧字节必须整体作废，否则会拼出静默损坏的文件。
    #[tokio::test]
    async fn resume_source_discards_breakpoint_when_source_changed() {
        let temp = std::env::temp_dir().join(format!("foru-src-change-{}", uuid::Uuid::new_v4()));
        let _ = tokio::fs::create_dir_all(&temp).await;
        let part = temp.join("model.gguf.part");
        tokio::fs::write(&part, b"old-bytes").await.unwrap();
        tokio::fs::write(segment_path(&part, 0), b"old-seg").await.unwrap();
        tokio::fs::write(part_source_path(&part), "hf:old/repo|model.gguf|false").await.unwrap();

        ensure_resume_source(&part, "hf:new/repo|model.gguf|false").await.unwrap();

        assert!(!part.is_file(), "换来源后旧 .part 必须删除");
        assert!(!segment_path(&part, 0).is_file(), "换来源后旧段必须删除");
        assert_eq!(
            tokio::fs::read_to_string(part_source_path(&part)).await.unwrap(),
            "hf:new/repo|model.gguf|false"
        );
        let _ = tokio::fs::remove_dir_all(&temp).await;
    }

    /// 删除任务必须清掉断点残留（.part / .part.segN / .segmeta / .src），
    /// 但绝不能碰已经下好的权重。
    #[tokio::test]
    async fn purge_task_files_removes_partials_and_keeps_finished_weights() {
        let temp = std::env::temp_dir().join(format!("foru-purge-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&temp).await.unwrap();

        // 单文件任务：残留全部消失，同名的已完成模型不动。
        let part = temp.join("model.gguf.part");
        tokio::fs::write(&part, b"half").await.unwrap();
        tokio::fs::write(segment_path(&part, 0), b"seg").await.unwrap();
        tokio::fs::write(segment_path(&part, 15), b"seg").await.unwrap();
        tokio::fs::write(segment_meta_path(&part), "123").await.unwrap();
        tokio::fs::write(part_source_path(&part), "hf:owner/repo|model.gguf|false").await.unwrap();
        tokio::fs::write(temp.join("model.gguf"), b"done").await.unwrap();

        purge_task_files(&temp, "model.gguf").await;

        assert!(!part.is_file());
        assert!(!segment_path(&part, 0).is_file());
        assert!(!segment_path(&part, 15).is_file());
        assert!(!segment_meta_path(&part).is_file());
        assert!(!part_source_path(&part).is_file());
        assert_eq!(tokio::fs::read(temp.join("model.gguf")).await.unwrap(), b"done");

        // bundle：删残留、保留权重，目录里一个权重都不剩时整体删掉。
        let bundle = temp.join("bundle");
        tokio::fs::create_dir_all(&bundle).await.unwrap();
        tokio::fs::write(bundle.join("model.safetensors.part"), b"half").await.unwrap();
        tokio::fs::write(bundle.join("model.safetensors.part.seg3"), b"seg").await.unwrap();
        tokio::fs::write(bundle.join("model.safetensors.part.src"), b"src").await.unwrap();
        tokio::fs::write(bundle.join("config.json"), b"{}").await.unwrap();
        // 名字里带 .part 的合法权重不能被当成断点删掉。
        tokio::fs::write(bundle.join("weights.part1.safetensors"), b"real").await.unwrap();

        purge_task_files(&temp, "bundle").await;

        assert!(bundle.is_dir(), "目录里还有权重文件时不能删目录");
        assert!(!bundle.join("model.safetensors.part").is_file());
        assert!(!bundle.join("model.safetensors.part.seg3").is_file());
        assert!(!bundle.join("model.safetensors.part.src").is_file());
        assert!(bundle.join("weights.part1.safetensors").is_file());

        let empty = temp.join("empty-bundle");
        tokio::fs::create_dir_all(&empty).await.unwrap();
        tokio::fs::write(empty.join("model.safetensors.part"), b"half").await.unwrap();
        tokio::fs::write(empty.join("config.json"), b"{}").await.unwrap();

        purge_task_files(&temp, "empty-bundle").await;

        assert!(!empty.exists(), "没有留下任何权重时应连目录一起删掉");

        let _ = tokio::fs::remove_dir_all(&temp).await;
    }

    /// 单文件主权重进独立文件夹；附属权重（mmproj / MTP）与「仅下载」保持平铺。
    #[test]
    fn single_file_dir_wraps_only_standalone_main_weights() {
        let root = Path::new("/models");
        assert_eq!(
            single_file_dir(root, "Spark-X2.6-4B-Q4_K_M.gguf", false),
            Some(root.join("Spark-X2.6-4B-Q4_K_M"))
        );
        assert_eq!(single_file_dir(root, "Spark-X2.6-4B-Q4_K_M.gguf", true), None);
        assert_eq!(single_file_dir(root, "mmproj-Spark-X2.6-4B-f16.gguf", false), None);
        assert_eq!(single_file_dir(root, "mtp-Spark-X2.6-4B-Q4_K_M.gguf", false), None);
        assert_eq!(single_file_dir(root, "model.safetensors", false), None);
    }

    /// 新版单文件任务：残留位于独立子目录；目录里没有完成权重时整目录回收，
    /// 有完成权重时保留目录与文件。
    #[tokio::test]
    async fn purge_task_files_handles_single_file_subdirectory() {
        let temp = std::env::temp_dir().join(format!("foru-purge-subdir-{}", uuid::Uuid::new_v4()));
        let dir = temp.join("Spark-X2.6-4B-Q4_K_M");
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let part = dir.join("Spark-X2.6-4B-Q4_K_M.gguf.part");
        tokio::fs::write(&part, b"half").await.unwrap();

        purge_task_files(&temp, "Spark-X2.6-4B-Q4_K_M.gguf").await;

        assert!(!part.is_file(), "子目录里的断点必须被清理");
        assert!(!dir.exists(), "没有任何完成权重时应回收空目录");

        // 已完成模型：只清残留，目录与文件保留。
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let done = dir.join("Spark-X2.6-4B-Q4_K_M.gguf");
        tokio::fs::write(&done, b"done").await.unwrap();
        tokio::fs::write(&part, b"half").await.unwrap();

        purge_task_files(&temp, "Spark-X2.6-4B-Q4_K_M.gguf").await;

        assert!(!part.is_file());
        assert_eq!(tokio::fs::read(&done).await.unwrap(), b"done");
        assert!(dir.is_dir());

        let _ = tokio::fs::remove_dir_all(&temp).await;
    }
}

fn emit(channel: &Channel<DownloadEvent>, event: DownloadEvent) {
    // 前端关闭面板导致通道断开时不影响下载主流程。
    let _ = channel.send(event);
}

/// 「重新下载」的旧文件备份守卫。旧文件先改名到 `.foru-backup`，只有新文件
/// 完整落盘并调用 `commit()` 后才删除备份；任何提前返回（取消/网络失败/
/// sha 不符/空间不足）都会由 Drop 把旧文件还原，保证原本可用的模型不丢失。
/// 用同步 std::fs：rename 是 O(1) 元数据操作，且仅在下载结束时执行，不在热路径。
struct RollbackBackup {
    backup: PathBuf,
    dest: PathBuf,
    committed: bool,
}

impl RollbackBackup {
    fn new(backup: PathBuf, dest: PathBuf) -> Self {
        Self { backup, dest, committed: false }
    }

    fn commit(mut self) {
        self.committed = true;
        let _ = std::fs::remove_file(&self.backup);
    }
}

impl Drop for RollbackBackup {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        // 新文件若已 rename 到 dest（理论上不应在 commit 前发生），先清掉再还原。
        if self.dest.exists() {
            let _ = std::fs::remove_file(&self.dest);
        }
        if self.backup.exists() {
            if let Err(error) = std::fs::rename(&self.backup, &self.dest) {
                log::warn!("回滚重新下载的旧文件失败：{}", error);
            }
        }
    }
}

async fn run_download(
    http: &reqwest::Client,
    db: &Db,
    models_dir: &Path,
    req: &DownloadRequest,
    file_name: &str,
    task_id: &str,
    control: &DownloadControl,
    channel: &Channel<DownloadEvent>,
    live: &Mutex<LiveProgress>,
) -> AppResult<()> {
    if control.cancelled() {
        return Err(AppError::Cancelled);
    }
    if let Some(files) = req.files.as_ref().filter(|f| !f.is_empty()) {
        return run_bundle_download(http, db, models_dir, req, files, file_name, task_id, control, channel, live).await;
    }
    let built_endpoints = build_endpoints(req);
    if built_endpoints.is_empty() {
        return Err(AppError::Download("需要提供 repo+file 或直链 url".into()));
    }
    // 单文件 GGUF 落到独立子目录（目录名 = 文件名去扩展名）：每个模型自成一个文件夹，
    // 后续配套的 mmproj / MTP 等附属权重天然与主模型同目录，删除时也能整目录回收。
    // 「仅下载」模式保持平铺在 downloads 目录，方便用户直接取用单个文件。
    let dest_dir = single_file_dir(models_dir, file_name, req.download_only)
        .unwrap_or_else(|| models_dir.to_path_buf());
    tokio::fs::create_dir_all(&dest_dir).await?;
    let dest = dest_dir.join(file_name);
    // 「重新下载」：旧文件先改名备份而不是直接删除。下载/校验全程失败时由 guard
    // 的 Drop 回滚，保证原本可用的模型不会因空间不足、网络失败、sha 不符或取消而丢失。
    let backup = dest_dir.join(format!("{file_name}.foru-backup"));
    let rollback = if dest.exists() {
        if req.overwrite_existing {
            let _ = tokio::fs::remove_file(&backup).await;
            tokio::fs::rename(&dest, &backup).await?;
            Some(RollbackBackup::new(backup, dest.clone()))
        } else {
            return Err(AppError::Download(format!(
                "目标文件已存在：{}，请先删除后重试",
                dest.display()
            )));
        }
    } else {
        None
    };
    let part = dest_dir.join(format!("{file_name}.part"));
    // 只有「重新下载」才清断点：中断 / 失败 / 重启后点「继续」必须接着已下的字节走，
    // 无条件删除会让每次续传都从零开始。
    // 注意不能删备份——那是失败回滚用的原文件。
    if req.overwrite_existing {
        let _ = tokio::fs::remove_file(&part).await;
        cleanup_segments(&part).await;
    }
    ensure_resume_source(&part, &dedup_key_of(req, file_name)).await?;

    // 并发探测所有源并按实测吞吐排序：镜像 header 快但正文慢时不再全段压在慢源上。
    let (total_hint, endpoints) = probe_sources(http, &built_endpoints).await;
    // 下载前空间预检：需要文件体积 ×1.1（留 .part + 分段拼接余量）。
    // 避免 20GB 模型下到 80% 才发现磁盘满、留下半截文件。
    if let Some(total) = total_hint.filter(|t| *t > 0) {
        if let Some(available) = available_disk_bytes(models_dir) {
            let required = (total as f64 * 1.1) as u64;
            if available < required {
                return Err(AppError::Download(format!(
                    // 十进制（1 GB = 1000³ 字节）：与下载进度、macOS Finder 的口径一致，
                    // 免得同一条消息里进度写 GB、空间提示写 GiB。
                    "磁盘空间不足：下载约需 {:.1} GB，当前可用 {:.1} GB。请清理磁盘后重试。",
                    required as f64 / 1_000_000_000.0,
                    available as f64 / 1_000_000_000.0,
                )));
            }
        }
    }
    record_live(Some(live), 0, total_hint, 0.0, None, 0.0, "downloading");
    emit(
        channel,
        DownloadEvent::Started {
            task_id: task_id.to_string(),
            file_name: file_name.to_string(),
            total: total_hint,
        },
    );

    let mut last_error = String::from("下载失败");
    for endpoint in &endpoints {
        for attempt in 0..2 {
            if control.cancelled() {
                emit(channel, DownloadEvent::Cancelled { received: file_len(&part).await });
                return Err(AppError::Cancelled);
            }
            // 大文件走分段并发（国内单连接限速时提速数倍）。
            // 临时失败（网络抖动）保留 .seg 断点交给外层重试，只有服务端不支持 Range
            // 才清掉分段回退单连接——否则一次抖动就会把几 GB 进度清零重下。
            let fetch_result = if total_hint.is_some_and(|t| t >= DOWNLOAD_SEGMENT_MIN_BYTES) && req.files.is_none() {
                match fetch_segmented(http, endpoint, &part, total_hint.unwrap(), control, channel, live, 0, None).await {
                    Ok(()) => Ok(()),
                    Err(AppError::Cancelled) => {
                        emit(channel, DownloadEvent::Cancelled { received: file_len(&part).await });
                        return Err(AppError::Cancelled);
                    }
                    Err(err) if is_range_unsupported(&err) => {
                        log::warn!("分段下载失败（服务端不支持 Range），回退单连接：{}", err.message());
                        cleanup_segments(&part).await;
                        fetch_to_part(http, endpoint, &part, total_hint, control, channel, Some(live)).await
                    }
                    Err(err) => Err(err),
                }
            } else {
                fetch_to_part(http, endpoint, &part, total_hint, control, channel, Some(live)).await
            };
            match fetch_result {
                Ok(()) => {
                    // 校验 sha256（有期望值时必须匹配）。
                    record_live(Some(live), total_hint.unwrap_or(0), total_hint, 0.0, None, 100.0, "verifying");
                    emit(channel, DownloadEvent::Verifying { progress: 0.0 });
                    let sha = match verify_sha(&part, channel, control).await {
                        Ok(sha) => sha,
                        Err(AppError::Cancelled) => {
                            // 校验中取消：不上报 Done、不落库；.part 保留供续传。
                            emit(channel, DownloadEvent::Cancelled { received: file_len(&part).await });
                            return Err(AppError::Cancelled);
                        }
                        Err(err) => return Err(err),
                    };
                    let expected = req
                        .expected_sha256_by_file
                        .as_ref()
                        .and_then(|map| map.get(file_name))
                        .or(req.expected_sha256.as_ref())
                        .map(|s| s.to_lowercase());
                    if let Some(expected) = expected {
                        if !expected.trim().is_empty() && expected != sha {
                            let _ = tokio::fs::remove_file(&part).await;
                            return Err(AppError::Download(
                                "sha256 校验失败，文件已删除，请重新下载".into(),
                            ));
                        }
                    }
                    // 校验通过后、落库前最后一道取消检查：校验耗时期间用户可能
                    // 又点了停止，此时不能再 rename/落库上报 Done。
                    if control.cancelled() {
                        emit(channel, DownloadEvent::Cancelled { received: file_len(&part).await });
                        return Err(AppError::Cancelled);
                    }
                    let size = file_len(&part).await;
                    tokio::fs::rename(&part, &dest).await?;
                    let _ = tokio::fs::remove_file(part_source_path(&part)).await;
                    // mmproj 是主模型的配套投影权重，不是可聊天模型。下载完成后只落盘，
                    // 不注册进模型库；启动时按同目录文件名自动配套 --mmproj。
                    // download_only 同理：用户只是借下载器拿文件，绝不污染模型列表。
                    let is_companion = scanner::is_mmproj_name(file_name);
                    // 与扫描器保持同一套 ID 规则：模型根目录下的相对路径。
                    // 单文件 GGUF 现在位于独立子目录，因此 ID 是 `<目录>/<文件名>`；
                    // 旧版平铺文件仍是 `<文件名>`，扫描时会自动归一。
                    let relative = dest
                        .strip_prefix(models_dir)
                        .unwrap_or(&dest)
                        .to_string_lossy()
                        .replace('\\', "/");
                    let model_id = if is_companion || req.download_only {
                        String::new()
                    } else {
                        format!("local:{relative}")
                    };
                    if !is_companion && !req.download_only {
                        let record = ModelRecord {
                            id: model_id.clone(),
                            source: "download".to_string(),
                            path: Some(dest.to_string_lossy().to_string()),
                            quant: scanner::infer_quant(file_name),
                            params_b: scanner::infer_params(file_name),
                            format: infer_format(file_name),
                            size_bytes: Some(size as i64),
                            sha256: Some(sha.clone()),
                            added_at: now_ms(),
                            has_projector: scanner::has_mmproj_for_file(&dest.to_string_lossy()),
                            repo: req.repo.clone(),
                            origin_url: source_url_of(req),
                            name: req
                                .repo
                                .clone()
                                .filter(|repo| !repo.trim().is_empty())
                                .unwrap_or_else(|| file_name.to_string()),
                        };
                        let rec = record.clone();
                        db::call(db, move |conn| store::upsert_model(conn, &rec)).await?;
                    }
                    record_live(Some(live), size, total_hint, 0.0, None, 100.0, "done");
                    emit(
                        channel,
                        DownloadEvent::Done {
                            model_id,
                            path: dest.to_string_lossy().to_string(),
                            sha256: sha,
                            size_bytes: size,
                            file_name: file_name.to_string(),
                        },
                    );
                    // 新文件已完整落盘，丢弃旧文件备份（不再回滚）。
                    if let Some(guard) = rollback {
                        guard.commit();
                    }
                    return Ok(());
                }
                Err(err) => {
                    if matches!(err, AppError::Cancelled) {
                        emit(channel, DownloadEvent::Cancelled { received: file_len(&part).await });
                        return Err(AppError::Cancelled);
                    }
                    last_error = err.message();
                    log::warn!("下载失败（{endpoint} 第 {attempt} 次）：{last_error}");
                    tokio::time::sleep(Duration::from_millis(600)).await;
                }
            }
        }
    }
    Err(AppError::Download(format!(
        "多次重试仍失败：{last_error}（已下载部分保留，可续传）"
    )))
}

fn infer_format(file_name: &str) -> String {
    let lower = file_name.to_ascii_lowercase();
    if lower.ends_with(".safetensors") || lower.ends_with(".npz") {
        "mlx".to_string()
    } else {
        "gguf".to_string()
    }
}

/// 优先保留用户粘贴的原链接；精选/在线搜索没有原链接时，按来源生成规范仓库地址。
fn source_url_of(req: &DownloadRequest) -> Option<String> {
    if let Some(url) = req.origin_url.as_deref().filter(|url| !url.trim().is_empty()) {
        return Some(url.to_string());
    }
    let repo = req.repo.as_deref()?.trim().trim_matches('/');
    if repo.is_empty() {
        return None;
    }
    let source = req.source.as_deref().unwrap_or("hf").to_ascii_lowercase();
    Some(if source == "modelscope" {
        format!("{}/{repo}", crate::engine::catalog::ms_web_root())
    } else {
        format!("https://huggingface.co/{repo}")
    })
}

/// 为 bundle 中的单个文件构造端点（复用主端点逻辑，只是替换 file）。
fn endpoints_for_bundle(req: &DownloadRequest, file: &str) -> Vec<String> {
    let single = DownloadRequest {
        file: Some(file.to_string()),
        file_name: None,
        ..req.clone()
    };
    build_endpoints(&single)
}

/// MLX bundle：把多个文件下载到同一子目录，注册为一个 MLX 模型。
/// 进度按已完成文件数折算，避免多文件互相覆盖单文件进度条。
async fn run_bundle_download(
    http: &reqwest::Client,
    db: &Db,
    models_dir: &Path,
    req: &DownloadRequest,
    files: &[String],
    bundle_name: &str,
    task_id: &str,
    control: &DownloadControl,
    channel: &Channel<DownloadEvent>,
    live: &Mutex<LiveProgress>,
) -> AppResult<()> {
    let dir = models_dir.join(bundle_name);
    // 目录已存在是「重试」的正常场景：上次失败/取消会留下 .part/.seg 分片。
    // 旧实现在这里直接报错要求用户删除，既丢掉已下载进度又无从下手。
    // 现在幂等复用目录，续传交给下游的 .part / .seg 逻辑。

    // 预先探测每个文件的大小，得到全局 total。
    // 这样 Started 就能带真实总量，前端立刻能显示百分比和剩余量，
    // 而不是 total=None 导致进度条永远停在 0。
    // 旧实现逐文件串行探测（14 个文件 × 最坏 12 秒 = 近 3 分钟），
    // 用户点完「下载完整模型目录」完全看不到任何动静。改为全部并发，
    // 总等待时间只等于最慢的一次探测，Started 也能尽快携带真实总量。
    // 限制并发 4，避免一次向镜像站打满 20+ 个 Range 请求被限流；
    // 同时按 index 汇总，buffer_unordered 的完成顺序不能影响文件体积对应关系。
    let mut probes = Vec::with_capacity(files.len());
    for (index, rel) in files.iter().enumerate() {
        let endpoints = endpoints_for_bundle(req, rel);
        probes.push(async move { (index, probe_total_any(http, &endpoints).await) });
    }
    let mut probed = futures_util::stream::iter(probes)
        .buffer_unordered(4)
        .collect::<Vec<_>>()
        .await;
    probed.sort_by_key(|(index, _)| *index);
    let file_totals: Vec<Option<u64>> = probed.into_iter().map(|(_, hint)| hint).collect();
    let grand_total: Option<u64> = file_totals.iter().copied().sum();

    tokio::fs::create_dir_all(&dir).await?;
    record_live(Some(live), 0, grand_total, 0.0, None, 0.0, "downloading");
    emit(channel, DownloadEvent::Started {
        task_id: task_id.to_string(),
        file_name: bundle_name.to_string(),
        total: grand_total,
    });

    let mut downloaded_bytes = 0u64;
    let bundle_started = Instant::now();
    for (rel, file_total) in files.iter().zip(file_totals.iter()) {
        if control.cancelled() {
            emit(channel, DownloadEvent::Cancelled { received: downloaded_bytes });
            return Err(AppError::Cancelled);
        }
        // 只取文件名，扁平存放到 bundle 目录，保持 scanner::is_mlx_bundle 可识别。
        let file_name = rel.rsplit('/').next().unwrap_or(rel);
        let safe = safe_file_name(file_name);
        let dest = dir.join(&safe);
        let part = dir.join(format!("{safe}.part"));

        // 「重新下载」显式授权覆盖：清掉已落盘文件与残留分片，强制重下。
        // 否则 bundle 分支会对已存在的 dest 直接 continue，一个文件都不重下却上报成功。
        if req.overwrite_existing {
            let _ = tokio::fs::remove_file(&dest).await;
            let _ = tokio::fs::remove_file(&part).await;
            cleanup_segments(&part).await;
        }
        // 断点与来源绑定：同名子目录换仓库续传会把两边字节混在一起。
        ensure_resume_source(&part, &format!("{}|{}", dedup_key_of(req, bundle_name), rel)).await?;

        // 上次已完整落盘的文件直接跳过，重试时只补未完成的部分。
        if dest.is_file() {
            let done_size = file_len(&dest).await;
            if done_size > 0 {
                downloaded_bytes += done_size;
                if let Some(total) = grand_total.filter(|t| *t > 0) {
                    let elapsed = bundle_started.elapsed().as_secs_f64().max(0.001);
                    let speed = downloaded_bytes as f64 / elapsed;
                    let eta = if speed > 0.0 && downloaded_bytes < total {
                        Some(((total - downloaded_bytes) as f64 / speed) as u64)
                    } else {
                        None
                    };
                    let percent = (downloaded_bytes as f64 / total as f64 * 100.0).min(100.0);
                    record_live(Some(live), downloaded_bytes.min(total), Some(total), speed, eta, percent, "downloading");
                    emit(channel, DownloadEvent::Progress {
                        received: downloaded_bytes.min(total),
                        total: Some(total),
                        speed_bps: speed,
                        eta_secs: eta,
                        percent,
                    });
                }
                continue;
            }
        }

        let endpoints = endpoints_for_bundle(req, rel);
        if endpoints.is_empty() {
            return Err(AppError::Download(format!("文件 {rel} 无法构造下载链接")));
        }
        let mut success = false;
        let mut last_error = String::new();
        for endpoint in &endpoints {
            for _attempt in 0..2 {
                // MLX 仓库里最大的 safetensors 常有 2~4GB：单连接拉镜像极慢。
                // 大文件同样启用 Range 分段并发，并把进度叠加到整批 bundle 的累计值上。
                // 临时失败保留 .seg 断点重试；只有服务端不支持 Range 才回退单连接。
                let segment_total = (*file_total).filter(|t| *t >= DOWNLOAD_SEGMENT_MIN_BYTES);
                let fetch_result = if let Some(total) = segment_total {
                    match fetch_segmented(
                        http, endpoint, &part, total, control, channel,
                        live, downloaded_bytes, grand_total,
                    ).await {
                        Ok(()) => Ok(()),
                        Err(AppError::Cancelled) => {
                            emit(channel, DownloadEvent::Cancelled { received: downloaded_bytes });
                            return Err(AppError::Cancelled);
                        }
                        Err(err) if is_range_unsupported(&err) => {
                            log::warn!("bundle 分段下载失败（服务端不支持 Range），回退单连接：{}", err.message());
                            cleanup_segments(&part).await;
                            fetch_to_part_with_progress(
                                http, endpoint, &part, *file_total, control, channel,
                                downloaded_bytes, grand_total, Some(live),
                            ).await
                        }
                        Err(err) => Err(err),
                    }
                } else {
                    fetch_to_part_with_progress(
                        http, endpoint, &part, *file_total, control, channel,
                        downloaded_bytes, grand_total, Some(live),
                    ).await
                };
                match fetch_result {
                    Ok(()) => { success = true; break; }
                    Err(AppError::Cancelled) => {
                        emit(channel, DownloadEvent::Cancelled { received: downloaded_bytes });
                        return Err(AppError::Cancelled);
                    }
                    Err(AppError::Paused) => {
                        // fetch 层已就地处理暂停/恢复；若恢复期间被取消会返回 Cancelled。
                        // 走到这里说明暂停发生在恢复等待的边缘，直接重试本文件。
                        continue;
                    }
                    Err(err) => { last_error = err.message(); }
                }
            }
            if success { break; }
        }
        if !success {
            return Err(AppError::Download(format!(
                "下载 {rel} 失败：{last_error}（已下载的部分保留）"
            )));
        }
        let size = file_len(&part).await;
        let expected_sha = req
            .expected_sha256_by_file
            .as_ref()
            .and_then(|map| map.get(rel).or_else(|| map.get(&safe)))
            .or(req.expected_sha256.as_ref().filter(|_| files.len() == 1))
            .map(|value| value.trim().to_ascii_lowercase())
            .filter(|value| !value.is_empty());
        if let Some(expected) = expected_sha {
            // 用可中止校验：大文件哈希期间用户点取消/暂停必须立刻响应，
            // 且逐文件发 Verifying 进度，不再只在结尾发一次 100%。
            let actual = verify_sha(&part, channel, control).await?;
            if expected != actual.to_ascii_lowercase() {
                let _ = tokio::fs::remove_file(&part).await;
                return Err(AppError::Download(format!("{rel} sha256 校验失败，文件已删除，请重新下载")));
            }
        }
        // 校验后到落库之间用户可能取消：此处再查一次，避免取消后仍 rename/入库/上报 Done。
        if control.cancelled() {
            return Err(AppError::Cancelled);
        }
        tokio::fs::rename(&part, &dest).await?;
        let _ = tokio::fs::remove_file(part_source_path(&part)).await;
        // 探测值可能与实际不符（例如 CDN 分块），以实际字节为准补齐差值。
        downloaded_bytes += size;
        // 每个文件完成后，用累计字节 + 全局 total 发一条连续的进度，
        // 保证即使小文件（config.json）瞬间下完，进度也单调推进而不回退。
        if let Some(total) = grand_total.filter(|t| *t > 0) {
            let received = downloaded_bytes.min(total);
            let elapsed = bundle_started.elapsed().as_secs_f64().max(0.001);
            let speed = downloaded_bytes as f64 / elapsed;
            let eta = if speed > 0.0 && downloaded_bytes < total {
                Some(((total - downloaded_bytes) as f64 / speed) as u64)
            } else {
                None
            };
            let percent = (downloaded_bytes as f64 / total as f64 * 100.0).min(100.0);
            record_live(Some(live), received, Some(total), speed, eta, percent, "downloading");
            emit(channel, DownloadEvent::Progress {
                received,
                total: Some(total),
                speed_bps: speed,
                eta_secs: eta,
                percent,
            });
        }
    }

    record_live(Some(live), downloaded_bytes, grand_total, 0.0, None, 100.0, "verifying");
    emit(channel, DownloadEvent::Verifying { progress: 100.0 });
    let (model_id, path) = if req.download_only {
        // 仅下载：文件留在 downloads 目录，不写模型库，Done 也不带 model_id。
        (String::new(), dir.to_string_lossy().to_string())
    } else {
        // GGUF 目录只注册主权重：视觉投影由同目录扫描自动追加 --mmproj，
        // MTP / LoRA 等附属权重不能单独运行，留在目录里即可。
        // 一个目录里选了多个量化时逐个注册，否则第二个量化会被藏起来。
        let mains = scanner::gguf_main_paths(&dir);
        if !mains.is_empty() {
            let mut first: Option<(String, String)> = None;
            for main in &mains {
                let name = main
                    .file_name()
                    .and_then(|value| value.to_str())
                    .unwrap_or(bundle_name)
                    .to_string();
                let record = ModelRecord {
                    id: format!("local:{name}"),
                    source: "download".to_string(),
                    path: Some(main.to_string_lossy().to_string()),
                    quant: scanner::infer_quant(&name),
                    params_b: scanner::infer_params(&name),
                    format: "gguf".to_string(),
                    size_bytes: Some(file_len(main).await as i64),
                    sha256: None,
                    added_at: now_ms(),
                    has_projector: scanner::has_mmproj_for_file(&main.to_string_lossy()),
                    repo: req.repo.clone(),
                    origin_url: source_url_of(req),
                    name: name.clone(),
                };
                let rec = record.clone();
                db::call(db, move |conn| store::upsert_model(conn, &rec)).await?;
                if first.is_none() {
                    first = Some((record.id, record.path.unwrap_or_default()));
                }
            }
            first.unwrap_or_default()
        } else {
            let format = scanner::bundle_format(bundle_name, &dir).to_string();
            let id = format!(
                "local:{}",
                dir.strip_prefix(models_dir).unwrap_or(&dir).to_string_lossy().replace('\\', "/")
            );
            let record = ModelRecord {
                id,
                source: "download".to_string(),
                path: Some(dir.to_string_lossy().to_string()),
                quant: scanner::infer_quant(bundle_name),
                params_b: scanner::infer_params(bundle_name),
                format,
                size_bytes: Some(downloaded_bytes as i64),
                sha256: None,
                added_at: now_ms(),
                has_projector: false,
                repo: req.repo.clone(),
                origin_url: source_url_of(req),
                name: req
                    .repo
                    .clone()
                    .filter(|repo| !repo.trim().is_empty())
                    .unwrap_or_else(|| bundle_name.to_string()),
            };
            let rec = record.clone();
            db::call(db, move |conn| store::upsert_model(conn, &rec)).await?;
            (record.id, record.path.unwrap_or_default())
        }
    };
    if control.cancelled() {
        return Err(AppError::Cancelled);
    }
    record_live(Some(live), downloaded_bytes, grand_total, 0.0, None, 100.0, "done");
    emit(channel, DownloadEvent::Done {
        model_id,
        path,
        sha256: String::new(),
        size_bytes: downloaded_bytes,
        file_name: bundle_name.to_string(),
    });
    Ok(())
}

async fn probe_total(http: &reqwest::Client, url: &str) -> Option<u64> {
    // HEAD 在部分 CDN / 镜像上很慢或被拒；改用 Range: bytes=0-0 的 GET，
    // 既拿到 Content-Range 总长，也顺带验证该端点能返回真实文件而非网页。
    let resp = http
        .get(url)
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .header(reqwest::header::RANGE, "bytes=0-0")
        .timeout(Duration::from_secs(DOWNLOAD_PROBE_TIMEOUT_SECS))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    if let Some(content_type) = resp.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()) {
        if content_type.to_ascii_lowercase().contains("text/html") {
            return None;
        }
    }
    parse_content_range_total(resp.headers())
        .or_else(|| {
            resp.headers()
                .get(reqwest::header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse().ok())
        })
}

/* ==================== 分段并发下载 ====================
 * 国内 CDN 常把单连接限速到几百 KB/s，但对同一文件开多条 Range 连接时
 * 每条都能跑满。这里把大文件切成 N 段并发下载，全部完成后按序拼接。
 * 设计约束：
 * - 只对「单文件 + total 已知 + 足够大」启用；bundle / 小文件 / 无 total 回退单连接。
 * - 共享 DownloadControl：暂停/取消对所有段同时生效，段内断点信息落在 .seg 文件。
 * - 进度单调汇总：每段只增不减，避免并发乱序导致进度倒退。
 * - 任一段失败：清理所有段文件，交给调用方回退单连接。
 */

/// 把文件总长切成 max_segments 段，返回每段的 (start, end) 闭区间。
/// 按文件大小自适应段数：超大文件用更多段摊薄单连接限速，常规文件保持默认。
/// 段数不宜过高——过多并发连接会触发 CDN 限流甚至临时封禁，反而更慢。
fn adaptive_segments(total: u64) -> usize {
    if total >= DOWNLOAD_LARGE_FILE_BYTES {
        DOWNLOAD_SEGMENTS_LARGE
    } else {
        DOWNLOAD_SEGMENTS
    }
}

fn segment_ranges(total: u64, max_segments: usize) -> Vec<(u64, u64)> {
    let count = (max_segments as u64).min(total.max(1));
    if count <= 1 {
        return vec![(0, total.saturating_sub(1))];
    }
    let base = total / count;
    let extra = total % count;
    let mut ranges = Vec::with_capacity(count as usize);
    let mut start = 0u64;
    for i in 0..count {
        let len = base + if i < extra { 1 } else { 0 };
        if len == 0 {
            break;
        }
        ranges.push((start, start + len - 1));
        start += len;
    }
    ranges
}

/// 分段下载里表示「服务端不支持 Range」的错误标记：只有这种情况才允许清掉
/// .seg 回退单连接，其它失败（网络抖动等）都必须保留断点等重试。
const RANGE_UNSUPPORTED_MARK: &str = "服务端不支持 Range";

fn is_range_unsupported(err: &AppError) -> bool {
    err.message().contains(RANGE_UNSUPPORTED_MARK)
}

/// 单段下载到独立的 .seg 文件，支持断点续传与暂停/取消。
/// seg_received 写入本段已收到字节数（含尚未落盘的缓冲），供进度汇总。
async fn fetch_one_segment(
    http: &reqwest::Client,
    url: &str,
    seg_path: &Path,
    start: u64,
    end: u64,
    control: &DownloadControl,
    seg_received: Arc<AtomicU64>,
) -> AppResult<()> {
    let seg_total = end - start + 1;
    // 416 重试标记：同一段遇到第二次 416 就放弃分段，交给调用方回退单连接。
    let mut seg_retried_416 = false;
    loop {
        // 会话开始先处理控制标志，避免暂停期间还发新请求。
        if control.cancelled() {
            return Err(AppError::Cancelled);
        }
        if control.paused() && !control.wait_resume().await {
            return Err(AppError::Cancelled);
        }
        let existing = file_len(seg_path).await.min(seg_total);
        // 原子写取代 Mutex：每段每网络块都要更新一次，8~12 段并发时
        // Mutex 会把 tokio worker 线程串行化；原子读改写无锁且不会中毒。
        seg_received.store(existing, Ordering::Relaxed);
        if existing >= seg_total {
            return Ok(());
        }

        let response = http
            .get(url)
            .header(reqwest::header::USER_AGENT, USER_AGENT)
            .header(reqwest::header::RANGE, format!("bytes={}-{}", start + existing, end))
            .send()
            .await?;
        let status = response.status();
        if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
            // 416 = 请求范围超出服务端文件末尾：说明残留 .seg 长度比服务端对应
            // 区间还长（换源、远端文件被替换、同名旧任务残留）。此时 existing 不变，
            // 单纯 sleep+continue 会永久循环刷 416。删除该段从头重下；若重下后仍 416
            // 则报错，让调用方回退单连接（服务端可能不支持 Range）。
            if seg_retried_416 {
                return Err(AppError::Download(format!(
                    "分段 {start} 范围不被服务端接受（HTTP 416，{RANGE_UNSUPPORTED_MARK}）"
                )));
            }
            let _ = tokio::fs::remove_file(seg_path).await;
            seg_retried_416 = true;
            continue;
        }
        if status != reqwest::StatusCode::PARTIAL_CONTENT {
            return Err(AppError::Download(format!(
                "分段下载 HTTP {status}（{RANGE_UNSUPPORTED_MARK}）"
            )));
        }
        if let Some(content_type) = response.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()) {
            if content_type.to_ascii_lowercase().contains("text/html") {
                return Err(AppError::Download("链接返回的是网页而非模型文件".into()));
            }
        }

        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(seg_path)
            .await?;
        let mut stream = response.bytes_stream();
        let mut reported = existing;
        let mut paused = false;
        let mut cancelled = false;
        // 段内写缓冲：网络 chunk 通常只有几 KB~几十 KB，逐块 write_all 会让每次
        // tokio::fs::File 写入都走一次 asyncify→spawn_blocking，4GB 文件按 16KB
        // chunk 算就是 26 万次阻塞线程切换（再乘 8~12 段并发）。
        // 这里与单连接路径（fetch_to_part_with_progress）对称地攒够
        // DOWNLOAD_CHUNK_BYTES(1MB) 再落一次盘，写 syscall 数降到 1/64。
        let mut buffer: Vec<u8> = Vec::with_capacity(DOWNLOAD_CHUNK_BYTES);
        loop {
            if control.cancelled() {
                cancelled = true;
                break;
            }
            if control.paused() {
                paused = true;
                break;
            }
            tokio::select! {
                biased;
                _ = control.changed.notified() => {
                    // 唤醒后重新检查控制标志；stream 未消费的 chunk 会留在流里，不丢。
                }
                next = stream.next() => match next {
                    Some(Ok(chunk)) => {
                        buffer.extend_from_slice(&chunk);
                        reported += chunk.len() as u64;
                        // 全局限速：多分段并发共享同一预算，不按段各跑一份。
                        rate_gate().consume(chunk.len() as u64).await;
                        if buffer.len() >= DOWNLOAD_CHUNK_BYTES {
                            file.write_all(&buffer).await?;
                            buffer.clear();
                        }
                        // 上报「已收到」而不是「已落盘」：与单连接路径同口径，
                        // 缓冲未满时进度不会停在 0。
                        seg_received.store(reported, Ordering::Relaxed);
                    }
                    Some(Err(err)) => {
                        // 出错也要把缓冲落盘：保留已收字节，断点续传才能接着下。
                        // 落盘失败不覆盖原始网络错误（错误信息保持不变）。
                        if !buffer.is_empty() {
                            let _ = file.write_all(&buffer).await;
                            buffer.clear();
                        }
                        let _ = file.flush().await;
                        return Err(err.into());
                    }
                    None => break,
                },
            }
        }
        // 退出内层循环（正常结束 / 暂停 / 取消）前必须把缓冲落盘，否则会出两个问题：
        // ① 段文件字节数与「它应占的区间」不一致，拼接后整体错位；
        // ② 下一轮 file_len() 读到偏小的长度，把「缓冲未落盘」误判成段没下完，
        //    重新请求已下过的区间。缓冲清空后文件长度才是真实进度。
        if !buffer.is_empty() {
            file.write_all(&buffer).await?;
            buffer.clear();
        }
        file.flush().await?;
        drop(file);
        drop(stream);

        if cancelled {
            return Err(AppError::Cancelled);
        }
        if paused {
            if !control.wait_resume().await {
                return Err(AppError::Cancelled);
            }
        }
    }
}

/// 分段并发下载主流程：下载所有段 → 汇总进度 → 拼接 → 清理。
/// 返回 Ok 表示 part 文件已就绪；Err 时调用方清理残留段文件并回退单连接。
async fn fetch_segmented(
    http: &reqwest::Client,
    url: &str,
    part: &Path,
    total: u64,
    control: &DownloadControl,
    channel: &Channel<DownloadEvent>,
    live: &Mutex<LiveProgress>,
    offset: u64,
    grand_total: Option<u64>,
) -> AppResult<()> {
    let ranges = segment_ranges(total, adaptive_segments(total));
    if ranges.len() <= 1 {
        return Err(AppError::Download("文件太小，无需分段".into()));
    }
    // 段边界完全由 total 决定：换源或远端文件更新让 total 变化时，残留 .seg 的字节
    // 与新区间对不上，续传会静默错位。用 .segmeta 记录切段时的 total，
    // 对不上就整体作废重下。
    let meta = segment_meta_path(part);
    let recorded = tokio::fs::read_to_string(&meta)
        .await
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok());
    if recorded != Some(total) {
        cleanup_segments(part).await;
        tokio::fs::write(&meta, total.to_string()).await?;
    }
    for (i, &(start, end)) in ranges.iter().enumerate() {
        let seg_path = segment_path(part, i);
        let existing = file_len(&seg_path).await;
        if existing > end - start + 1 {
            // 残留脏数据（超过本段长度）：删掉重下该段。
            let _ = tokio::fs::remove_file(&seg_path).await;
        }
    }
    // 每段一个原子计数器：段任务每收到一个网络块就 store 一次，
    // 汇总循环每 100ms 读一次全部段。用 AtomicU64 取代 Mutex<u64>：
    // Mutex 会让 8~12 个段任务在争锁时互相阻塞，且毒化后计数会永久丢值。
    let seg_received: Vec<Arc<AtomicU64>> = (0..ranges.len())
        .map(|_| Arc::new(AtomicU64::new(0)))
        .collect();

    let start_time = Instant::now();
    let mut last_emit = Instant::now() - Duration::from_millis(DOWNLOAD_PROGRESS_MS);
    let mut first_emit = true;
    let mut handles = Vec::with_capacity(ranges.len());
    for (i, &(start, end)) in ranges.iter().enumerate() {
        let seg_path = segment_path(part, i);
        let counter = seg_received[i].clone();
        let http = http.clone();
        let url = url.to_string();
        let control = control.clone();
        handles.push(tokio::spawn(async move {
            fetch_one_segment(&http, &url, &seg_path, start, end, &control, counter).await
        }));
    }

    // 进度汇总循环：等待所有段，同时按固定间隔把各段字节汇总上报。
    // 用 100ms 轮询段完成状态，既不阻塞进度刷新，也不必引入额外 channel。
    loop {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let received: u64 = seg_received.iter()
            .map(|c| c.load(Ordering::Relaxed))
            .sum();
        if first_emit || last_emit.elapsed() >= Duration::from_millis(DOWNLOAD_PROGRESS_MS) {
            first_emit = false;
            last_emit = Instant::now();
            let paused = control.paused() && !control.cancelled();
            if paused {
                // 暂停时 emit_progress_ctx 会强制写 "downloading"，这里单独记录暂停态。
                let (global_received, effective_total, _, _, percent) =
                    progress_values(received, Some(total), 0.0, 0, offset, grand_total);
                record_live(Some(live), global_received, effective_total, 0.0, None, percent, "paused");
            } else {
                // emit_progress_ctx 内部按累计字节/耗时算出真实速度与 ETA，并写入 live 快照，
                // 前端轮询与 Channel 事件据此显示「剩余 X 秒」（旧代码 ETA 恒为 None）。
                emit_progress_ctx(channel, received, Some(total), 0, start_time, offset, grand_total, Some(live));
            }
        }
        // 段是否全部结束：轮询完成状态，避免阻塞进度刷新。
        if handles.iter().all(|h| h.is_finished()) {
            break;
        }
    }

    let mut result: AppResult<()> = Ok(());
    for handle in handles {
        match handle.await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                if result.is_ok() {
                    result = Err(err);
                }
            }
            Err(_) => {
                if result.is_ok() {
                    result = Err(AppError::Download("分段任务异常终止".into()));
                }
            }
        }
    }
    if let Err(err) = &result {
        // 保留 .seg 断点，不删；回退单连接时也用不到它们，但下次重试可复用。
        if matches!(err, AppError::Cancelled) {
            emit(channel, DownloadEvent::Cancelled { received: offset });
        }
        return result;
    }

    // 全部段完成：按序拼接成 part。
    // 拼接仍走 tokio::io::copy 的流式拷贝（不会把整文件读进内存），但两端各套一层
    // 1MB 缓冲：tokio::io::copy 默认只用 8KB 缓冲，每 8KB 就是一次 read + 一次
    // write 的 asyncify→spawn_blocking，4GB 文件要跳上百万次阻塞线程。
    // 套上 DOWNLOAD_CHUNK_BYTES(1MB) 缓冲后 syscall 数降到 1/128，字节布局不变。
    let mut out = tokio::fs::File::create(part).await?;
    for i in 0..ranges.len() {
        let seg_path = segment_path(part, i);
        let seg = tokio::fs::File::open(&seg_path).await?;
        // 读侧：BufReader 把 8KB 级的读聚合成 1MB 级的读 syscall。
        let mut seg_reader = tokio::io::BufReader::with_capacity(DOWNLOAD_CHUNK_BYTES, seg);
        // 写侧：BufWriter 把 8KB 级的写聚合成 1MB 级的写 syscall。
        let mut out_writer = tokio::io::BufWriter::with_capacity(DOWNLOAD_CHUNK_BYTES, &mut out);
        tokio::io::copy(&mut seg_reader, &mut out_writer).await?;
        // copy 不会替我们 flush 写侧缓冲：每段写完立即刷，
        // 保证 part 里始终是「已完整写入的整段」，而不是缓冲里的半段。
        out_writer.flush().await?;
        drop(seg_reader);
        let _ = tokio::fs::remove_file(&seg_path).await;
    }
    out.flush().await?;
    out.sync_all().await?;
    let assembled = file_len(part).await;
    if assembled != total {
        return Err(AppError::Download(format!(
            "分段拼接大小不符（{assembled}/{total}）"
        )));
    }
    let _ = tokio::fs::remove_file(&meta).await;
    emit_progress_ctx(channel, total, Some(total), 0, start_time, 0, None, Some(live));
    Ok(())
}

fn segment_path(part: &Path, index: usize) -> PathBuf {
    let mut name = part.as_os_str().to_os_string();
    name.push(format!(".seg{index}"));
    PathBuf::from(name)
}

/// 记录切段时的 total，与 .seg 成套出现：total 变了就不能复用旧段。
fn segment_meta_path(part: &Path) -> PathBuf {
    let mut name = part.as_os_str().to_os_string();
    name.push(".segmeta");
    PathBuf::from(name)
}

/// 记录断点属于哪个来源（仓库 / 直链）。同名文件换来源续传会把两边字节混在一起，
/// 来源键对不上就作废断点重下。
fn part_source_path(part: &Path) -> PathBuf {
    let mut name = part.as_os_str().to_os_string();
    name.push(".src");
    PathBuf::from(name)
}

/// 断点与来源绑定：来源一致才复用 `.part` / `.seg`，换来源则整体作废。
///
/// 记录缺失时保留已下字节：那是本次升级之前留下的断点，没有任何证据表明它来自
/// 别的仓库，清掉等于让用户重下几 GB；后续续传由 `.segmeta` 与 sha256 兜底。
async fn ensure_resume_source(part: &Path, source_key: &str) -> AppResult<()> {
    let meta = part_source_path(part);
    let recorded = tokio::fs::read_to_string(&meta).await.ok();
    match recorded.as_deref() {
        Some(key) if key == source_key => {}
        None => tokio::fs::write(&meta, source_key).await?,
        Some(_) => {
            let _ = tokio::fs::remove_file(part).await;
            cleanup_segments(part).await;
            tokio::fs::write(&meta, source_key).await?;
        }
    }
    Ok(())
}

/// 清理所有残留段文件与段元数据（覆盖自适应段数上限）。
async fn cleanup_segments(part: &Path) {
    for i in 0..DOWNLOAD_SEGMENTS_MAX {
        let _ = tokio::fs::remove_file(segment_path(part, i)).await;
    }
    let _ = tokio::fs::remove_file(segment_meta_path(part)).await;
}

/// 删掉一个断点留下的全部未完成文件（`.part` / `.part.segN` / `.segmeta` / `.src`）。
async fn purge_partials(part: &Path) {
    let _ = tokio::fs::remove_file(part).await;
    cleanup_segments(part).await;
    let _ = tokio::fs::remove_file(part_source_path(part)).await;
}

/// 是否是断点残留文件（`<name>.part` / `.part.segN` / `.part.segmeta` / `.part.src`）。
///
/// 必须是完整后缀而不是「包含 .part」：`weights.part1.safetensors` 这种合法权重
/// 也会命中后者，删除任务时不能把它一起删掉。
fn is_partial_name(name: &str) -> bool {
    name.ends_with(".part") || name.contains(".part.seg") || name.ends_with(".part.src")
}

/// 删除任务留下的未完成文件。
///
/// 暂停与取消都必须保留断点（用户还要接着下），只有用户明确删除任务时才走这里——
/// 否则几 GB 的半截文件会一直躺在模型目录里占盘。已下载完成的模型文件不动：
/// 删除下载记录不等于删除用户已经下好的模型。
pub async fn purge_task_files(root: &Path, file_name: &str) {
    // 新版单文件 GGUF 落在独立子目录；旧版平铺在根目录。两者都要能清理。
    let work_dir = single_file_work_dir(root, file_name);
    let target = work_dir.join(file_name);
    if !target.is_dir() {
        purge_partials(&work_dir.join(format!("{file_name}.part"))).await;
        if work_dir.as_path() != root && work_dir.is_dir() {
            // 子目录里只剩断点/元数据、没有任何完成权重时整目录回收。
            // 有备份文件时保留目录：那是失败重下时用来回滚的旧模型。
            let empty = std::fs::read_dir(&work_dir)
                .map(|mut entries| entries.next().is_none())
                .unwrap_or(false);
            if empty {
                let _ = tokio::fs::remove_dir_all(&work_dir).await;
            }
        }
        return;
    }
    // bundle：删子目录里的全部残留；目录里若已没有任何权重文件（本次下载没留下
    // 可用模型）就整体删掉，避免留一个只有配置的空目录。
    let Ok(mut entries) = tokio::fs::read_dir(&target).await else { return };
    let mut has_weight = false;
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_partial_name(&name) {
            let _ = tokio::fs::remove_file(entry.path()).await;
            continue;
        }
        if entry.path().is_file() && crate::engine::compat::is_weight_file(&name) {
            has_weight = true;
        }
    }
    if !has_weight {
        let _ = tokio::fs::remove_dir_all(&target).await;
    }
}

/// 单文件下载源探测：并发拉每个源的前 256KB，按实测吞吐排序。
/// 旧实现只取「最先返回 header 的源」，镜像 header 快但正文慢时会选错源，
/// 8~12 段全压在慢源上正是「号称加速却只有几 MB/s」的常见原因。
/// 这里用真实字节数/耗时选择最快的源，并把探测结果写日志便于诊断。
async fn probe_sources(http: &reqwest::Client, urls: &[String]) -> (Option<u64>, Vec<String>) {
    let probe_bytes = 256 * 1024usize;
    let mut pending = FuturesUnordered::new();
    for (index, url) in urls.iter().enumerate() {
        let http = http.clone();
        let url = url.clone();
        pending.push(async move {
            let started = Instant::now();
            let result = async {
                let resp = http
                    .get(&url)
                    .header(reqwest::header::USER_AGENT, USER_AGENT)
                    .header(reqwest::header::RANGE, format!("bytes=0-{}", probe_bytes - 1))
                    .timeout(Duration::from_secs(DOWNLOAD_PROBE_TIMEOUT_SECS))
                    .send()
                    .await
                    .ok()?;
                if !resp.status().is_success() {
                    return None;
                }
                if let Some(content_type) = resp.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()) {
                    if content_type.to_ascii_lowercase().contains("text/html") {
                        return None;
                    }
                }
                let total = parse_content_range_total(resp.headers()).or_else(|| {
                    resp.headers()
                        .get(reqwest::header::CONTENT_LENGTH)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.parse().ok())
                });
                let mut stream = resp.bytes_stream();
                let mut bytes = 0usize;
                while let Some(Ok(chunk)) = stream.next().await {
                    bytes += chunk.len();
                    if bytes >= probe_bytes {
                        break;
                    }
                }
                if bytes == 0 {
                    return None;
                }
                let speed = bytes as f64 / started.elapsed().as_secs_f64().max(0.001);
                Some((index, url, total, speed))
            }
            .await;
            result
        });
    }
    let mut measured: Vec<(usize, String, Option<u64>, f64)> = Vec::new();
    while let Some(result) = pending.next().await {
        if let Some(item) = result {
            measured.push(item);
        }
    }
    measured.sort_by(|a, b| b.3.total_cmp(&a.3));
    for (_, url, total, speed) in &measured {
        log::info!("下载源探测 {url}：{:.1} MB/s，总长 {:?}", speed / 1024.0 / 1024.0, total);
    }
    let total = measured.iter().find_map(|(_, _, total, _)| *total);
    let mut ordered: Vec<String> = measured.into_iter().map(|(_, url, _, _)| url).collect();
    // 探测失败的源放到末尾保留兜底机会（例如镜像临时 5xx、直连随后恢复）。
    for (index, url) in urls.iter().enumerate() {
        if !ordered.iter().any(|chosen| chosen == url) {
            ordered.push(url.clone());
            let _ = index;
        }
    }
    (total, ordered)
}

async fn probe_total_any(http: &reqwest::Client, urls: &[String]) -> Option<u64> {
    // 并发探测所有端点，取「最先完成且有效」的长度。
    // 旧实现虽然并发发起，却按数组顺序 await：直连卡住时镜像明明秒回也要干等。
    let mut pending = FuturesUnordered::new();
    for url in urls {
        let http = http.clone();
        let url = url.clone();
        pending.push(async move { probe_total(&http, &url).await });
    }
    while let Some(result) = pending.next().await {
        if let Some(total) = result {
            return Some(total);
        }
    }
    None
}

async fn file_len(path: &Path) -> u64 {
    tokio::fs::metadata(path).await.map(|m| m.len()).unwrap_or(0)
}

/// 单文件下载（保持原语义：进度以本文件为基准）。
async fn fetch_to_part(
    http: &reqwest::Client,
    url: &str,
    part: &Path,
    total_hint: Option<u64>,
    control: &DownloadControl,
    channel: &Channel<DownloadEvent>,
    live: Option<&Mutex<LiveProgress>>,
) -> AppResult<()> {
    fetch_to_part_with_progress(http, url, part, total_hint, control, channel, 0, None, live).await
}

/// 带全局进度上下文的下载：offset 为已完成的累计字节，grand_total 为整批总量。
/// bundle 内每个文件把自身进度叠加到 offset 上，前端看到的是一条单调连续的进度流。
/// 暂停/取消通过 DownloadControl 的 Notify 在等待网络数据时即时唤醒；暂停会先
/// 把已收字节落盘、发 Paused 事件，恢复后重新发起 Range 请求从 .part 末尾续传。
async fn fetch_to_part_with_progress(
    http: &reqwest::Client,
    url: &str,
    part: &Path,
    total_hint: Option<u64>,
    control: &DownloadControl,
    channel: &Channel<DownloadEvent>,
    offset: u64,
    grand_total: Option<u64>,
    live: Option<&Mutex<LiveProgress>>,
) -> AppResult<()> {
    // 进入时若已暂停（例如暂停恰好落在文件间隙），先停下来等待恢复。
    if control.paused() {
        let received = offset.saturating_add(file_len(part).await);
        record_live(live, received, grand_total, 0.0, None, 0.0, "paused");
        emit(channel, DownloadEvent::Paused { received });
        if !control.wait_resume().await {
            emit(channel, DownloadEvent::Cancelled { received });
            return Err(AppError::Cancelled);
        }
        emit(channel, DownloadEvent::Resumed { received });
    }

    // 外层会话：每次暂停恢复后重新发一次 Range 请求，实现断点续传。
    'session: loop {
        if control.cancelled() {
            emit(channel, DownloadEvent::Cancelled { received: offset.saturating_add(file_len(part).await) });
            return Err(AppError::Cancelled);
        }

        let existing = file_len(part).await;
        let response = http
            .get(url)
            .header(reqwest::header::USER_AGENT, USER_AGENT)
            .header(reqwest::header::RANGE, format!("bytes={existing}-"))
            .send()
            .await?;

        let status = response.status();
        // 防止把仓库网页/file-view 页面当权重保存：HTML 一律拒绝。
        if let Some(content_type) = response.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()) {
            if content_type.to_ascii_lowercase().contains("text/html") {
                return Err(AppError::Download(
                    "链接返回的是网页而非模型文件，请粘贴文件直链或使用模型库搜索后下载".into(),
                ));
            }
        }
        let mut written = existing;
        let total = if status == reqwest::StatusCode::PARTIAL_CONTENT {
            parse_content_range_total(response.headers()).or(total_hint)
        } else if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
            // 416 = 请求范围超出服务端文件末尾。若已知预期总长且本地明显不足，
            // 说明是残留的残缺 .part（或远端文件被替换），绝不能当成功交给校验，
            // 否则几百字节的残片会被 rename 成模型并 upsert。删除 .part 强制从头重下。
            if existing == 0 {
                return Err(AppError::Download(
                    "下载范围错误（HTTP 416）：源文件为空或链接无效".into(),
                ));
            }
            if let Some(total) = total_hint.filter(|t| *t > 0) {
                if existing < total {
                    let _ = tokio::fs::remove_file(part).await;
                    return Err(AppError::Download(format!(
                        "已下载文件不完整（{} / {} 字节），已清除并从源头重下",
                        existing, total
                    )));
                }
            }
            // 无预期长度时，服务端返回 416 即认为已到文件末尾。
            return Ok(());
        } else if status.is_success() {
            if existing > 0 {
                // 服务端不支持续传：从头开始。
                written = 0;
            }
            response
                .headers()
                .get(reqwest::header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok())
                .or(total_hint)
        } else {
            return Err(AppError::Download(format!("HTTP {status}")));
        };

        let mut file = if written == 0 {
            tokio::fs::File::create(part).await?
        } else {
            tokio::fs::OpenOptions::new().append(true).open(part).await?
        };

        let start = Instant::now();
        let start_bytes = written;
        let mut last_emit = Instant::now() - Duration::from_millis(DOWNLOAD_PROGRESS_MS);
        let mut first_chunk = true;
        let mut buffer: Vec<u8> = Vec::with_capacity(DOWNLOAD_CHUNK_BYTES);
        let mut stream = response.bytes_stream();

        let mut paused = false;
        let mut cancelled = false;
        loop {
            // 控制标志检查不阻塞，优先于读取下一个数据块。
            if control.cancelled() {
                cancelled = true;
                break;
            }
            if control.paused() {
                paused = true;
                break;
            }
            tokio::select! {
                biased;
                // 暂停/取消信号随时唤醒，无需等下一个数据块。
                _ = control.changed.notified() => {}
                maybe = stream.next() => {
                    match maybe {
                        Some(Ok(chunk)) => {
                            buffer.extend_from_slice(&chunk);
                            // 全局限速：与分段路径共用同一份每秒预算。
                            rate_gate().consume(chunk.len() as u64).await;
                            if buffer.len() >= DOWNLOAD_CHUNK_BYTES {
                                file.write_all(&buffer).await?;
                                written += buffer.len() as u64;
                                buffer.clear();
                            }
                            // 上报「已收到」而不是「已落盘」：缓冲未满时旧口径会让进度停在 0。
                            if first_chunk || last_emit.elapsed() >= Duration::from_millis(DOWNLOAD_PROGRESS_MS) {
                                first_chunk = false;
                                last_emit = Instant::now();
                                emit_progress_ctx(
                                    channel,
                                    written.saturating_add(buffer.len() as u64),
                                    total,
                                    start_bytes,
                                    start,
                                    offset,
                                    grand_total,
                                    live,
                                );
                            }
                        }
                        Some(Err(err)) => {
                            if !buffer.is_empty() { file.write_all(&buffer).await?; }
                            file.flush().await?;
                            return Err(err.into());
                        }
                        None => break,
                    }
                }
            }
        }

        // 会话结束前把缓冲落盘，保证暂停/取消后 .part 是完整的续传起点。
        if !buffer.is_empty() {
            file.write_all(&buffer).await?;
            written += buffer.len() as u64;
        }
        file.flush().await?;
        file.sync_all().await?;
        drop(file);
        drop(stream);

        let received = offset.saturating_add(written);
        if cancelled {
            emit(channel, DownloadEvent::Cancelled { received });
            return Err(AppError::Cancelled);
        }

        emit_progress_ctx(channel, written, total, start_bytes, start, offset, grand_total, live);

        if paused {
            record_live(live, received, grand_total, 0.0, None, 0.0, "paused");
            emit(channel, DownloadEvent::Paused { received });
            if !control.wait_resume().await {
                emit(channel, DownloadEvent::Cancelled { received });
                return Err(AppError::Cancelled);
            }
            record_live(live, received, grand_total, 0.0, None, 0.0, "downloading");
            emit(channel, DownloadEvent::Resumed { received });
            // 重新发起 Range 请求：existing 会读到刚落盘的 .part 大小。
            continue 'session;
        }

        if let Some(total) = total {
            if written < total {
                return Err(AppError::Download(format!(
                    "连接提前关闭（{written}/{total} 字节）"
                )));
            }
        }
        return Ok(());
    }
}

fn parse_content_range_total(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let value = headers.get(reqwest::header::CONTENT_RANGE)?.to_str().ok()?;
    let total = value.rsplit('/').next()?.trim();
    total.parse().ok()
}

/// 带全局上下文的进度上报。
/// - offset：本文件之前已完成的累计字节；grand_total：整批总字节。
/// - 有 grand_total 时：received/percent 都以全局口径计算，speed 用本文件的瞬时速度，
///   eta 用全局剩余量 / 瞬时速度，前端得到一条连续、单调、有总量和速度的进度流。
/// - 无 grand_total 时退化为单文件口径（兼容原有行为）。
/// 进度数值的纯计算：把「本文件已写字节」映射为「全局累计字节 + 百分比」。
/// 抽成纯函数便于单测锁定 bundle 进度不再回退、total 不再丢失。
fn progress_values(
    written: u64,
    total: Option<u64>,
    elapsed_secs: f64,
    start_bytes: u64,
    offset: u64,
    grand_total: Option<u64>,
) -> (u64, Option<u64>, f64, Option<u64>, f64) {
    let speed = (written.saturating_sub(start_bytes)) as f64 / elapsed_secs.max(0.001);
    let (received, effective_total) = match grand_total.filter(|t| *t > 0) {
        Some(gt) => (offset.saturating_add(written).min(gt), Some(gt)),
        None => (written, total),
    };
    let remaining = effective_total.map(|t| t.saturating_sub(received));
    let eta = remaining.filter(|_| speed > 1.0).map(|r| (r as f64 / speed) as u64);
    let percent = effective_total
        .filter(|t| *t > 0)
        .map(|t| (received as f64 / t as f64 * 100.0).min(100.0))
        .unwrap_or(0.0);
    (received, effective_total, speed, eta, percent)
}

/// 把实时进度写入任务快照，供 download_active 轮询兜底。
fn record_live(
    live: Option<&Mutex<LiveProgress>>,
    received: u64,
    total: Option<u64>,
    speed: f64,
    eta: Option<u64>,
    percent: f64,
    status: &str,
) {
    if let Some(l) = live {
        if let Ok(mut p) = l.lock() {
            p.received = received;
            p.total = total;
            p.speed_bps = speed;
            p.eta_secs = eta;
            p.percent = percent;
            p.status = status.to_string();
        }
    }
}

fn emit_progress_ctx(
    channel: &Channel<DownloadEvent>,
    written: u64,
    total: Option<u64>,
    start_bytes: u64,
    start: Instant,
    offset: u64,
    grand_total: Option<u64>,
    live: Option<&Mutex<LiveProgress>>,
) {
    let elapsed = start.elapsed().as_secs_f64();
    let (received, effective_total, speed, eta, percent) =
        progress_values(written, total, elapsed, start_bytes, offset, grand_total);
    record_live(
        live,
        received,
        effective_total,
        speed,
        eta,
        percent,
        "downloading",
    );
    emit(
        channel,
        DownloadEvent::Progress {
            received,
            total: effective_total,
            speed_bps: speed,
            eta_secs: eta,
            percent,
        },
    );
}

async fn verify_sha(
    path: &Path,
    channel: &Channel<DownloadEvent>,
    cancel: &DownloadControl,
) -> AppResult<String> {
    let path = path.to_path_buf();
    let total = file_len(&path).await;
    let channel = channel.clone();
    let cancel = cancel.clone();
    tokio::task::spawn_blocking(move || {
        let mut last = Instant::now() - Duration::from_millis(300);
        // 大文件哈希可能耗时数秒：校验中取消必须能立刻中断，否则用户点了
        // 取消仍会被落库并上报 Done。回调里检查 cancel 让哈希循环提前退出。
        let result = hash::sha256_file_sync_cancel(&path, |read| {
            if last.elapsed() >= Duration::from_millis(300) {
                last = Instant::now();
                let progress = if total > 0 {
                    read as f64 / total as f64 * 100.0
                } else {
                    0.0
                };
                let _ = channel.send(DownloadEvent::Verifying { progress });
            }
            cancel.cancelled()
        });
        match result {
            Ok(Some(sha)) => Ok(sha),
            Ok(None) => Err(AppError::Cancelled),
            Err(err) => Err(err),
        }
    })
    .await
    .map_err(|e| AppError::Download(format!("校验任务失败: {e}")))?
}


#[cfg(test)]
mod download_event_serde_tests {
    use super::*;

    /// 前端所有 DownloadEvent 字段按 camelCase 读取（见 types.ts）。
    /// content 内字段若退回 snake_case，会直接导致重复幽灵行与进度丢失。
    #[test]
    fn download_events_serialize_fields_as_camel_case() {
        let starting = serde_json::to_value(DownloadEvent::Starting {
            task_id: "T0".into(),
            file_name: "model.gguf".into(),
        })
        .unwrap();
        assert_eq!(starting["event"], "starting");
        assert_eq!(starting["data"]["taskId"], "T0");
        assert_eq!(starting["data"]["fileName"], "model.gguf");

        let started = serde_json::to_value(DownloadEvent::Started {
            task_id: "T1".into(),
            file_name: "model.gguf".into(),
            total: Some(1024),
        })
        .unwrap();
        assert_eq!(started["event"], "started");
        assert_eq!(started["data"]["taskId"], "T1");
        assert_eq!(started["data"]["fileName"], "model.gguf");
        assert!(started["data"].get("task_id").is_none());

        let progress = serde_json::to_value(DownloadEvent::Progress {
            received: 100,
            total: Some(1024),
            speed_bps: 50.0,
            eta_secs: Some(2),
            percent: 9.7,
        })
        .unwrap();
        assert_eq!(progress["event"], "progress");
        assert_eq!(progress["data"]["speedBps"], 50.0);
        assert_eq!(progress["data"]["etaSecs"], 2);
        assert!(progress["data"].get("speed_bps").is_none());

        let done = serde_json::to_value(DownloadEvent::Done {
            model_id: "m1".into(),
            path: "/p".into(),
            sha256: "abc".into(),
            size_bytes: 1024,
            file_name: "model.gguf".into(),
        })
        .unwrap();
        assert_eq!(done["data"]["modelId"], "m1");
        assert_eq!(done["data"]["sizeBytes"], 1024);
        assert_eq!(done["data"]["fileName"], "model.gguf");

        let paused = serde_json::to_value(DownloadEvent::Paused { received: 7 }).unwrap();
        assert_eq!(paused["event"], "paused");
        assert_eq!(paused["data"]["received"], 7);
    }
}
