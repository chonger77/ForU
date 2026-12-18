//! 工作区相关命令：扫描目录摘要、审批回应、撤销智能体的文件修改、提交前检查。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tauri::State;

use crate::error::{AppError, AppResult};
use crate::infra::approval as approval_repo;
use crate::infra::checkpoint::{self, CheckpointFile, CheckpointMeta, CheckpointRestore};
use crate::infra::diff::{CheckpointDiff, compare as compare_checkpoints};
use crate::infra::db;
use crate::infra::diagnostics::{self, Diagnostic, DiagnosticCommand, DiagnosticCounts, DiagnosticReport};
use crate::infra::fsutil::now_ms;
use crate::infra::store;
use crate::types::ApprovalStatus;
use crate::infra::workspace::{self, AgentPermission, GitHunks, GitOverview, Workspace, WorkspaceSummary};
use crate::state::{AppState, ApprovalDecision};

/// 按会话配置构造工作区。检查类命令只读或由用户显式触发，
/// 因此不继承「只读」档位；危险命令过滤与超时仍由 run_check 统一约束。
async fn session_workspace(state: &AppState, session_id: &str) -> AppResult<Workspace> {
    let db = state.db.clone();
    let sid = session_id.to_string();
    let config = db::call(&db, move |conn| store::get_session_config(conn, &sid)).await?;
    let db = state.db.clone();
    let settings = db::call(&db, move |conn| Ok(crate::commands::settings::load_config(conn))).await?;
    let configured = PathBuf::from(config.workspace_path.trim());
    if !configured.is_dir() {
        return Err(AppError::Config(
            "本会话还没有可用的工作区，请先在右栏选择项目文件夹".into(),
        ));
    }
    let root = crate::infra::worktree::resolve_workspace_root(
        &configured,
        &config.active_worktree,
        &state.paths.data_dir,
    )?;
    Ok(Workspace {
        root,
        permission: AgentPermission::Full,
        max_files: settings.agent_max_index_files.clamp(20, 5000) as usize,
        max_read_bytes: settings.agent_max_read_kb.clamp(8, 2048) as usize * 1024,
        max_shell_secs: settings.agent_shell_timeout_secs.clamp(1, 600) as u64,
        extra_excludes: settings.agent_excluded_dirs.clone(),
        backup_dir: state
            .paths
            .data_dir
            .join("workspace-backups")
            .join(session_id),
    })
}

/// 扫描工作区，返回文件数量与关键文件。只读，不会修改用户文件。
#[tauri::command]
pub async fn workspace_scan(
    state: State<'_, AppState>,
    path: String,
    max_files: Option<u32>,
) -> AppResult<WorkspaceSummary> {
    let root = PathBuf::from(path.trim());
    if !root.is_dir() {
        return Err(AppError::Config("所选路径不是文件夹".into()));
    }
    let db = state.db.clone();
    let settings = db::call(&db, move |conn| Ok(crate::commands::settings::load_config(conn))).await?;
    let max = max_files
        .map(|value| value as usize)
        .unwrap_or(settings.agent_max_index_files.clamp(20, 5000) as usize);
    tokio::task::spawn_blocking(move || workspace::scan(&root, max, &settings.agent_excluded_dirs))
        .await
        .map_err(|e| AppError::Config(format!("扫描工作区失败：{e}")))?
}

/// 输入框 `@` 引用的候选文件列表（只读路径，不读文件内容）。
#[tauri::command]
pub async fn workspace_mentions(
    state: State<'_, AppState>,
    session_id: String,
    query: Option<String>,
    limit: Option<u32>,
) -> AppResult<Vec<String>> {
    let ws = session_workspace(&state, &session_id).await?;
    let query = query.unwrap_or_default();
    let limit = limit.unwrap_or(40).clamp(1, 200) as usize;
    tokio::task::spawn_blocking(move || workspace::list_mentions(&ws, &query, limit))
        .await
        .map_err(|e| AppError::Config(format!("读取文件列表失败：{e}")))
}

/// 回应用户对一次工具操作的审批：allow / allow_session / deny（可附带拒绝理由）。
/// 「本会话允许此类」由后端在收到决定时按请求自带的 session/category 记录，
/// 前端无需重复传递，避免两个来源不一致。
///
/// P3.2 B3：先原子持久化决策（仅 pending 可写，终态/重复点击返回 false），
/// 落库成功后才唤醒等待中的 Agent。**持久化失败一律不 respond**，让等待侧
/// 走超时/拒绝路径，绝不因 DB 异常默认放行。等待侧 `await_approval` 收到
/// 决策后会再次幂等落库（CAS 返回 false 属正常），并据此决定是否放行工具。
#[tauri::command]
pub async fn agent_approval_respond(
    state: State<'_, AppState>,
    request_id: String,
    decision: String,
    reason: Option<String>,
) -> AppResult<bool> {
    let parsed = ApprovalDecision::parse(&decision, reason);
    let (status, decision_value, decision_reason): (ApprovalStatus, &str, Option<String>) =
        match &parsed {
            ApprovalDecision::Allow => (
                ApprovalStatus::Approved,
                approval_repo::decision::ALLOW,
                None,
            ),
            ApprovalDecision::AllowSession => (
                ApprovalStatus::Approved,
                approval_repo::decision::ALLOW_SESSION,
                None,
            ),
            ApprovalDecision::Deny(reason) => (
                ApprovalStatus::Rejected,
                approval_repo::decision::DENY,
                reason.clone(),
            ),
        };

    let db = state.db.clone();
    let rid = request_id.clone();
    let status_copy = status;
    let value = decision_value.to_string();
    // 先持久化决策；记录不存在（如普通会话尚未落库）或已是终态时返回 false。
    let applied = db::call(&db, move |conn| {
        approval_repo::decide(
            conn,
            &rid,
            status_copy,
            &value,
            decision_reason.as_deref(),
            now_ms(),
        )
    })
    .await?;
    if !applied {
        // 重复决策 / 旧 turn 迟到决策 / 已过期：不唤醒任何 waiter。
        return Ok(false);
    }
    Ok(state.approvals.respond(&request_id, parsed))
}

/// 撤销条目：由前端根据工具调用结果构造（单步撤销时只有一条）。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoItem {
    /// 工作区内的相对路径。
    pub path: String,
    /// 覆盖/修改前的备份文件绝对路径；新建文件时为 null。
    #[serde(default)]
    pub backup: Option<String>,
    /// created=新建（无备份则删除）；overwritten/edited=用备份恢复。
    #[serde(default)]
    pub action: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoOutcome {
    pub restored: u32,
    pub deleted: u32,
    pub errors: Vec<String>,
}

/// 批量撤销本会话的文件修改。
///
/// 安全边界与服务端写入工具完全一致：目标路径必须落在会话工作区内，
/// 备份文件必须位于本会话的备份目录内，绝不接受前端传来的任意绝对路径。
#[tauri::command]
pub async fn agent_undo_batch(
    state: State<'_, AppState>,
    session_id: String,
    items: Vec<UndoItem>,
) -> AppResult<UndoOutcome> {
    if items.is_empty() {
        return Ok(UndoOutcome {
            restored: 0,
            deleted: 0,
            errors: Vec::new(),
        });
    }
    let db = state.db.clone();
    let sid = session_id.clone();
    let config = db::call(&db, move |conn| store::get_session_config(conn, &sid)).await?;
    let root = PathBuf::from(config.workspace_path.trim());
    if !root.is_dir() {
        return Err(AppError::Config("本会话的工作区已不存在，无法撤销".into()));
    }
    let backup_root = state
        .paths
        .data_dir
        .join("workspace-backups")
        .join(&session_id);
    // 备份目录可能因从未写过文件而不存在；存在时必须先解析为真实路径再比较前缀。
    let backup_root = backup_root.canonicalize().unwrap_or(backup_root);
    let ws = Workspace::sandbox(root, backup_root.clone());

    tokio::task::spawn_blocking(move || {
        let mut restored = 0u32;
        let mut deleted = 0u32;
        let mut errors = Vec::new();
        for item in items {
            let outcome = (|| -> AppResult<()> {
                let target = ws.resolve(&item.path)?;
                match item.backup.as_deref() {
                    Some(backup) if item.action != "created" => {
                        let real = PathBuf::from(backup).canonicalize().map_err(|_| {
                            AppError::Config("备份文件不存在，无法恢复".into())
                        })?;
                        if !real.starts_with(&backup_root) {
                            return Err(AppError::Config(
                                "备份路径不在本会话的备份目录内".into(),
                            ));
                        }
                        if !real.is_file() {
                            return Err(AppError::Config("备份文件已不存在，无法恢复".into()));
                        }
                        if let Some(parent) = target.parent() {
                            std::fs::create_dir_all(parent)?;
                        }
                        std::fs::copy(&real, &target)?;
                        restored += 1;
                    }
                    _ if item.action == "created" => {
                        // 新建的文件：撤销即删除；已不存在视为撤销成功（幂等）。
                        if target.is_file() {
                            std::fs::remove_file(&target)?;
                            deleted += 1;
                        }
                    }
                    _ => {
                        return Err(AppError::Config("缺少备份文件，无法恢复该文件".into()));
                    }
                }
                Ok(())
            })();
            if let Err(error) = outcome {
                errors.push(format!("{}：{}", item.path, error.message()));
            }
        }
        Ok::<UndoOutcome, AppError>(UndoOutcome {
            restored,
            deleted,
            errors,
        })
    })
    .await
    .map_err(|e| AppError::Config(format!("撤销失败：{e}")))?
}

/// 用户从对话代码块「写入工作区」：与智能体写入共用沙箱、备份与大小校验。
/// 由用户点击触发，因此不需要再做工具审批；原文件会自动备份，可用撤销恢复。
#[tauri::command]
pub async fn workspace_write_file(
    state: State<'_, AppState>,
    session_id: String,
    path: String,
    content: String,
) -> AppResult<serde_json::Value> {
    let ws = session_workspace(&state, &session_id).await?;
    let rel = path.trim();
    if rel.is_empty() {
        return Err(AppError::Config("请填写要写入的相对路径".into()));
    }
    workspace::write_file(&ws, rel, &content)
}

/// 提交前检查：读取工作区的 git 分支、改动文件与增删行数。
#[tauri::command]
pub async fn workspace_git_check(
    state: State<'_, AppState>,
    session_id: String,
) -> AppResult<GitOverview> {
    let ws = session_workspace(&state, &session_id).await?;
    tokio::task::spawn_blocking(move || workspace::git_overview(&ws.root))
        .await
        .map_err(|e| AppError::Config(format!("读取 git 状态失败：{e}")))
}

/// 查看工作区当前 diff（工作区 / 已暂存区，可按文件过滤）。
#[tauri::command]
pub async fn workspace_git_diff(
    state: State<'_, AppState>,
    session_id: String,
    path: Option<String>,
    staged: Option<bool>,
) -> AppResult<String> {
    let ws = session_workspace(&state, &session_id).await?;
    tokio::task::spawn_blocking(move || {
        workspace::git_diff_text(&ws.root, path.as_deref(), staged.unwrap_or(false))
    })
    .await
    .map_err(|e| AppError::Config(format!("读取 diff 失败：{e}")))?
}

/// 逐 hunk 审阅：把工作区 diff 拆成「文件 → 改动块」，每块带可撤销标记。
#[tauri::command]
pub async fn workspace_git_hunks(
    state: State<'_, AppState>,
    session_id: String,
    staged: Option<bool>,
) -> AppResult<GitHunks> {
    let ws = session_workspace(&state, &session_id).await?;
    let staged = staged.unwrap_or(false);
    tokio::task::spawn_blocking(move || workspace::git_diff_hunks(&ws.root, staged))
        .await
        .map_err(|e| AppError::Config(format!("读取 diff 失败：{e}")))?
}

/// 撤销单个改动块（反向应用该 hunk），不影响同文件的其它改动块。
#[tauri::command]
pub async fn workspace_revert_hunk(
    state: State<'_, AppState>,
    session_id: String,
    path: String,
    index: usize,
    staged: Option<bool>,
) -> AppResult<serde_json::Value> {
    let ws = session_workspace(&state, &session_id).await?;
    let staged = staged.unwrap_or(false);
    tokio::task::spawn_blocking(move || {
        workspace::git_revert_hunk(&ws.root, &path, index, staged)
    })
    .await
    .map_err(|e| AppError::Config(format!("撤销改动失败：{e}")))?
}

/// 同一条检查命令连续失败这么多次就停下：继续自动修只会重复烧 token，
/// 交给用户判断（改命令、缩小范围或手动介入）。
const MAX_VERIFY_ATTEMPTS: u32 = 3;

/// 一次检查命令的结果（运行测试/构建/类型检查）。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskRun {
    pub command: String,
    pub ok: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub duration_ms: u64,
    pub timeout_secs: u64,
    pub stdout: String,
    pub stderr: String,
    /// 失败时的高信号摘要：含错误关键词的行 + 尾部日志，可直接回灌模型。
    pub error_summary: String,
    /// 失败分类：type / lint / test / build / timeout / unknown（通过时为空）。
    pub kind: String,
    /// 定向修复提示：告诉模型先看什么。
    pub repair_hint: String,
    /// 状态机状态：passed / failed / exhausted（触顶）。
    pub status: String,
    /// 本次验证周期内第几次运行（跨重启累计）。
    pub attempts: u32,
    /// 是否已触顶：再自动修复也不会继续。
    pub exhausted: bool,
    /// 结构化诊断条目（提交前检查直接用它们展示与回灌模型）。
    pub diagnostics: Vec<Diagnostic>,
    /// 按级别统计的诊断数量。
    pub diagnostic_counts: DiagnosticCounts,
    /// 命中的解析器标签（rustc-json / tsc / eslint / generic / none）。
    pub parser: String,
}

/// 在工作区执行检查命令。用于「运行测试 → 让模型修复 → 自动复跑」闭环。
#[tauri::command]
pub async fn workspace_task_run(
    state: State<'_, AppState>,
    session_id: String,
    command: String,
    timeout_secs: Option<u32>,
) -> AppResult<TaskRun> {
    let ws = session_workspace(&state, &session_id).await?;
    if command.trim().is_empty() {
        return Err(AppError::Config("先填写要运行的测试/检查命令".into()));
    }
    let value = workspace::run_check(&ws, &command, timeout_secs).await?;
    let stdout = value
        .get("stdout")
        .and_then(|item| item.as_str())
        .unwrap_or_default()
        .to_string();
    let stderr = value
        .get("stderr")
        .and_then(|item| item.as_str())
        .unwrap_or_default()
        .to_string();
    let exit_code = value
        .get("exitCode")
        .and_then(|item| item.as_i64())
        .map(|code| code as i32);
    let timed_out = value
        .get("timedOut")
        .and_then(|item| item.as_bool())
        .unwrap_or(false);
    let duration_ms = value
        .get("durationMs")
        .and_then(|item| item.as_u64())
        .unwrap_or_default();
    let timeout_secs = value
        .get("timeoutSecs")
        .and_then(|item| item.as_u64())
        .unwrap_or_default();
    let ok = !timed_out && exit_code == Some(0);
    let error_summary = if ok {
        String::new()
    } else if timed_out {
        format!("命令执行超过 {timeout_secs} 秒被终止，可能陷入等待输入或死循环。")
    } else {
        workspace::summarize_failure(&stdout, &stderr, 4000)
    };
    // 结构化诊断：与原始日志一起返回，前端可直接按文件/行定位，
    // 「让模型修复」也能回灌结构化的错误列表而不是整段日志。
    let (mut diagnostics, parser) = diagnostics::parse_output(&ws.root, &stdout, &stderr);
    let diagnostic_counts = diagnostics::counts(&diagnostics);
    diagnostics.truncate(200);
    let command_text = command.trim().to_string();
    // 验证状态机：按（会话, 命令）累计尝试次数，失败分类落库，
    // 重启后仍能接着修，也能判断是否已触顶。
    let kind = if ok {
        String::new()
    } else if timed_out {
        "timeout".to_string()
    } else {
        workspace::classify_failure(&command_text, &format!("{stdout}\n{stderr}")).to_string()
    };
    let db = state.db.clone();
    let sid = session_id.clone();
    let cmd = command_text.clone();
    let previous = db::call(&db, move |conn| store::list_agent_checks(conn, &sid)).await?;
    let attempts = previous
        .iter()
        .find(|item| item.command == cmd)
        // 上一轮已通过（或没有记录）时重置计数：新的验证周期从 1 开始。
        .filter(|item| item.status != "passed")
        .map(|item| item.attempts)
        .unwrap_or(0)
        + 1;
    let exhausted = !ok && attempts >= MAX_VERIFY_ATTEMPTS;
    let status = if ok {
        "passed"
    } else if exhausted {
        "exhausted"
    } else {
        "failed"
    };
    let record = store::AgentCheckRecord {
        session_id: session_id.clone(),
        command: cmd.clone(),
        kind: if kind.is_empty() {
            "unknown".to_string()
        } else {
            kind.clone()
        },
        status: status.to_string(),
        attempts,
        exit_code,
        failure_summary: error_summary.chars().take(1000).collect(),
        updated_at: crate::infra::fsutil::now_ms(),
    };
    let db = state.db.clone();
    db::call(&db, move |conn| store::upsert_agent_check(conn, &record)).await?;
    // 同步诊断指纹：下一轮自动诊断能据此判断「哪些是修好的、哪些是新冒出来的」。
    state
        .diagnostics
        .remember(&session_id, &command_text, diagnostics::keys(&diagnostics));
    Ok(TaskRun {
        command: command_text,
        ok,
        exit_code,
        timed_out,
        duration_ms,
        timeout_secs,
        stdout,
        stderr,
        error_summary,
        repair_hint: if ok {
            String::new()
        } else {
            workspace::repair_hint(&kind).to_string()
        },
        kind,
        status: status.to_string(),
        attempts,
        exhausted,
        diagnostics,
        diagnostic_counts,
        parser,
    })
}

/// 读取本会话的验证状态（跨重启恢复「上次验证结果 + 已试次数」）。
#[tauri::command]
pub async fn agent_check_state(
    state: State<'_, AppState>,
    session_id: String,
) -> AppResult<Vec<store::AgentCheckRecord>> {
    let db = state.db.clone();
    db::call(&db, move |conn| store::list_agent_checks(conn, &session_id)).await
}

/// 清除验证状态：给了 command 只清该命令，否则清空整个会话。
/// 用户改命令或想重新开始一轮验证时调用。
#[tauri::command]
pub async fn agent_check_clear(
    state: State<'_, AppState>,
    session_id: String,
    command: Option<String>,
) -> AppResult<()> {
    let db = state.db.clone();
    let sid = session_id.clone();
    db::call(&db, move |conn| {
        store::clear_agent_checks(conn, &sid, command.as_deref())
    })
    .await?;
    // 验证状态与诊断指纹必须一起清：只清计数不清指纹，下一轮会把旧条目
    // 全算成「仍未修复」，模型据此判断「修了等于没修」。
    state.diagnostics.clear(&session_id);
    Ok(())
}

/// 当前工作区建议使用的诊断命令：设置里手填的命令优先，否则按项目类型自动检测。
/// 返回 None 表示无法判断，需要用户在面板里手动输入。
#[tauri::command]
pub async fn workspace_diagnostics_command(
    state: State<'_, AppState>,
    session_id: String,
) -> AppResult<Option<DiagnosticCommand>> {
    let ws = session_workspace(&state, &session_id).await?;
    let db = state.db.clone();
    let settings = db::call(&db, move |conn| Ok(crate::commands::settings::load_config(conn))).await?;
    let configured = settings.agent_diagnose_command.trim().to_string();
    if !configured.is_empty() {
        return Ok(Some(DiagnosticCommand {
            label: diagnostics::command_label(&configured),
            command: configured,
        }));
    }
    let root = ws.root.clone();
    Ok(
        tokio::task::spawn_blocking(move || diagnostics::detect_command(&root))
            .await
            .ok()
            .flatten(),
    )
}

/// 运行结构化诊断：返回按文件/级别分组所需的条目、原始摘要，以及与上次相比的新增/已修复数量。
#[tauri::command]
pub async fn workspace_diagnostics(
    state: State<'_, AppState>,
    session_id: String,
    command: Option<String>,
    timeout_secs: Option<u32>,
) -> AppResult<DiagnosticReport> {
    let ws = session_workspace(&state, &session_id).await?;
    let db = state.db.clone();
    let settings = db::call(&db, move |conn| Ok(crate::commands::settings::load_config(conn))).await?;
    let configured = settings.agent_diagnose_command.trim().to_string();
    let requested = command
        .map(|item| item.trim().to_string())
        .filter(|item| !item.is_empty())
        .or_else(|| (!configured.is_empty()).then_some(configured));
    let detected = {
        let root = ws.root.clone();
        tokio::task::spawn_blocking(move || diagnostics::detect_command(&root))
            .await
            .ok()
            .flatten()
    };
    let (cmd, label) = match requested {
        Some(cmd) => {
            let label = diagnostics::command_label(&cmd);
            (cmd, label)
        }
        None => match detected {
            Some(found) => (found.command, found.label),
            None => {
                return Err(AppError::Config(
                    "没有检测到可用的诊断命令。请在设置里填写自动诊断命令，或在面板里手动输入（例如 cargo check / pnpm exec tsc --noEmit）。".into(),
                ))
            }
        },
    };
    let value = workspace::run_check(&ws, &cmd, timeout_secs).await?;
    let mut report = diagnostics::report_from_output(&ws.root, &cmd, &label, &value);
    let current = diagnostics::keys(&report.diagnostics);
    // 只有同一条命令才做对比：换了命令以后「新增/已修复」没有意义。
    let previous = state
        .diagnostics
        .get(&session_id)
        .filter(|snapshot| snapshot.command == cmd)
        .map(|snapshot| snapshot.keys)
        .unwrap_or_default();
    report.new_count = current.difference(&previous).count() as u32;
    report.fixed_count = previous.difference(&current).count() as u32;
    state.diagnostics.remember(&session_id, &cmd, current);
    Ok(report)
}

/// 列出工作区目录结构（只读，供右侧工作区文件浏览器使用）。
#[tauri::command]
pub async fn workspace_list_files(
    state: State<'_, AppState>,
    session_id: String,
    path: Option<String>,
    depth: Option<u32>,
) -> AppResult<serde_json::Value> {
    let ws = session_workspace(&state, &session_id).await?;
    let rel = path.unwrap_or_default();
    let depth = depth.unwrap_or(2);
    tokio::task::spawn_blocking(move || workspace::list_dir(&ws, &rel, depth))
        .await
        .map_err(|e| AppError::Config(format!("列出工作区目录失败：{e}")))?
}

/// 暂存工作区更改（paths 为空表示暂存全部）。
#[tauri::command]
pub async fn workspace_git_stage(
    state: State<'_, AppState>,
    session_id: String,
    paths: Option<Vec<String>>,
) -> AppResult<serde_json::Value> {
    let ws = session_workspace(&state, &session_id).await?;
    let paths = paths.unwrap_or_default();
    tokio::task::spawn_blocking(move || workspace::git_stage(&ws.root, &paths))
        .await
        .map_err(|e| AppError::Config(format!("暂存文件失败：{e}")))?
}

/// 提交工作区更改（无暂存文件时自动暂存全部后提交）。
#[tauri::command]
pub async fn workspace_git_commit(
    state: State<'_, AppState>,
    session_id: String,
    message: String,
) -> AppResult<serde_json::Value> {
    let ws = session_workspace(&state, &session_id).await?;
    tokio::task::spawn_blocking(move || workspace::git_commit(&ws.root, &message, true))
        .await
        .map_err(|e| AppError::Config(format!("Git 提交失败：{e}")))?
}

/// 为当前工作区生成初始化 AGENTS.md 规则模板。
#[tauri::command]
pub async fn workspace_create_rules(
    state: State<'_, AppState>,
    session_id: String,
) -> AppResult<serde_json::Value> {
    let ws = session_workspace(&state, &session_id).await?;
    tokio::task::spawn_blocking(move || workspace::create_rules_template(&ws.root))
        .await
        .map_err(|e| AppError::Config(format!("创建规则模板失败：{e}")))?
}

/// 读取会话工作区的项目记忆（.foru/MEMORY.md）。
#[tauri::command]
pub async fn workspace_memory_get(
    state: State<'_, AppState>,
    session_id: String,
) -> AppResult<serde_json::Value> {
    let ws = session_workspace(&state, &session_id).await?;
    tokio::task::spawn_blocking(move || {
        let content = crate::infra::project_memory::read(&ws);
        let entries = crate::infra::project_memory::entries(&content);
        Ok::<serde_json::Value, AppError>(serde_json::json!({
            "path": crate::infra::project_memory::MEMORY_REL,
            "content": content,
            "entries": entries,
        }))
    })
    .await
    .map_err(|e| AppError::Config(format!("读取项目记忆失败：{e}")))?
}

/// 整份替换项目记忆（用户在面板里手动编辑/删除条目）。
#[tauri::command]
pub async fn workspace_memory_set(
    state: State<'_, AppState>,
    session_id: String,
    content: String,
) -> AppResult<serde_json::Value> {
    let ws = session_workspace(&state, &session_id).await?;
    tokio::task::spawn_blocking(move || crate::infra::project_memory::set_content(&ws, &content))
        .await
        .map_err(|e| AppError::Config(format!("保存项目记忆失败：{e}")))?
}

/// 列出某会话的工作区检查点（最新在前，不含正文）。
#[tauri::command]
pub async fn checkpoint_list(
    state: State<'_, AppState>,
    session_id: String,
) -> AppResult<Vec<CheckpointMeta>> {
    let data_dir = state.paths.data_dir.clone();
    tokio::task::spawn_blocking(move || checkpoint::list(&data_dir, &session_id))
        .await
        .map_err(|e| AppError::Config(format!("读取检查点失败：{e}")))?
}

/// 手动创建一个检查点（用户点了「建立检查点」或在会话开始时自动调用）。
#[tauri::command]
pub async fn checkpoint_create(
    state: State<'_, AppState>,
    session_id: String,
    label: Option<String>,
) -> AppResult<Option<CheckpointMeta>> {
    let ws = session_workspace(&state, &session_id).await?;
    let data_dir = state.paths.data_dir.clone();
    let sid = session_id.clone();
    tokio::task::spawn_blocking(move || {
        checkpoint::create(
            &data_dir,
            &sid,
            &ws.root,
            &ws.extra_excludes,
            label.as_deref().unwrap_or("手动检查点"),
        )
        .map(|cp| cp.map(|cp| cp.meta))
    })
    .await
    .map_err(|e| AppError::Config(format!("创建检查点失败：{e}")))?
}

/// 把工作区整体回退到某个检查点。
#[tauri::command]
pub async fn checkpoint_restore(
    state: State<'_, AppState>,
    session_id: String,
    checkpoint_id: String,
) -> AppResult<CheckpointRestore> {
    let ws = session_workspace(&state, &session_id).await?;
    if !ws.permission.can_write() {
        return Err(AppError::Config(
            "回退检查点需要「可改写文件」权限，请先在右栏调整".into(),
        ));
    }
    let data_dir = state.paths.data_dir.clone();
    let sid = session_id.clone();
    tokio::task::spawn_blocking(move || {
        let cp = checkpoint::load(&data_dir, &sid, &checkpoint_id)?;
        checkpoint::restore(&ws, &cp)
    })
    .await
    .map_err(|e| AppError::Config(format!("回退检查点失败：{e}")))?
}

/// 对比两个检查点（或检查点与当前工作区）。
/// 任一侧传特殊 id `working` 即表示「此刻的工作区文件」，因此可以直接看
/// 「某个检查点之后又改了什么」，不必先手动建立新检查点。
#[tauri::command]
pub async fn checkpoint_diff(
    state: State<'_, AppState>,
    session_id: String,
    from_id: String,
    to_id: String,
) -> AppResult<CheckpointDiff> {
    const WORKING: &str = "working";
    let data_dir = state.paths.data_dir.clone();
    let sid = session_id.clone();
    // 只有涉及当前工作区时才需要构造 Workspace（会读一次会话配置）。
    let ws = if from_id == WORKING || to_id == WORKING {
        Some(session_workspace(&state, &session_id).await?)
    } else {
        None
    };
    let root = ws.as_ref().map(|item| item.root.clone());
    let extra_excludes = ws.map(|item| item.extra_excludes).unwrap_or_default();

    tokio::task::spawn_blocking(move || {
        let load = |id: &str| -> AppResult<(Vec<CheckpointFile>, String)> {
            if id == WORKING {
                let root = root.as_ref().ok_or_else(|| {
                    AppError::Config("当前工作区不可用，请先在右栏选择项目文件夹".into())
                })?;
                let (files, _, _) = checkpoint::snapshot_text_files(root, &extra_excludes);
                Ok((files, "当前工作区".into()))
            } else {
                let cp = checkpoint::load(&data_dir, &sid, id)?;
                let label = cp.meta.label.clone();
                Ok((cp.files, label))
            }
        };
        let (from_files, from_label) = load(&from_id)?;
        let (to_files, to_label) = load(&to_id)?;
        Ok::<CheckpointDiff, AppError>(compare_checkpoints(
            &from_files,
            &from_id,
            &from_label,
            &to_files,
            &to_id,
            &to_label,
        ))
    })
    .await
    .map_err(|e| AppError::Config(format!("对比检查点失败：{e}")))?
}

/// 删除单个检查点。
#[tauri::command]
pub async fn checkpoint_delete(
    state: State<'_, AppState>,
    session_id: String,
    checkpoint_id: String,
) -> AppResult<bool> {
    let data_dir = state.paths.data_dir.clone();
    tokio::task::spawn_blocking(move || checkpoint::delete(&data_dir, &session_id, &checkpoint_id))
        .await
        .map_err(|e| AppError::Config(format!("删除检查点失败：{e}")))?
}

/// 清空某会话的全部检查点（释放磁盘）。
#[tauri::command]
pub async fn checkpoint_clear(
    state: State<'_, AppState>,
    session_id: String,
) -> AppResult<usize> {
    let data_dir = state.paths.data_dir.clone();
    tokio::task::spawn_blocking(move || checkpoint::clear(&data_dir, &session_id))
        .await
        .map_err(|e| AppError::Config(format!("清空检查点失败：{e}")))?
}

/// 诊断定位预览：读取某个文件的一段内容（前端点击 `文件:行:列` 时使用）。
#[tauri::command]
pub async fn workspace_read_file(
    state: State<'_, AppState>,
    session_id: String,
    path: String,
    offset: Option<u32>,
    limit: Option<u32>,
) -> AppResult<serde_json::Value> {
    let ws = session_workspace(&state, &session_id).await?;
    tokio::task::spawn_blocking(move || workspace::read_file(&ws, &path, offset, limit))
        .await
        .map_err(|e| AppError::Config(format!("读取文件失败：{e}")))?
}
