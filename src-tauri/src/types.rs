//! 前后端共享 DTO（字段与 `src/lib/types.ts` 严格对齐）。

use serde::{Deserialize, Serialize};

use crate::constants::DEFAULT_SYSTEM_PROMPT;
use crate::engine::compat::FileRole;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRecord {
    pub id: String,
    pub title: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub model_id: Option<String>,
    /// 派生来源会话 id；NULL 表示这是根会话（非派生）。
    #[serde(default)]
    pub parent_session_id: Option<String>,
    /// 派生分叉点的消息 id（原会话内）；NULL 表示无对应分叉点。
    #[serde(default)]
    pub fork_message_id: Option<String>,
}

/// 会话级模型配置：非空字段覆盖全局设置；use_global 表示整体跟随全局。
/// P3.2 B1：Agent Task 六态。普通 Session 不使用（status=NULL）。
/// completed 仅代表当前执行 turn 正常完成，不代表任务目标永久完成。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Pending,
    Running,
    WaitingApproval,
    Completed,
    Failed,
    Cancelled,
}

impl TaskStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            TaskStatus::Pending => "pending",
            TaskStatus::Running => "running",
            TaskStatus::WaitingApproval => "waiting_approval",
            TaskStatus::Completed => "completed",
            TaskStatus::Failed => "failed",
            TaskStatus::Cancelled => "cancelled",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "pending" => Some(TaskStatus::Pending),
            "running" => Some(TaskStatus::Running),
            "waiting_approval" => Some(TaskStatus::WaitingApproval),
            "completed" => Some(TaskStatus::Completed),
            "failed" => Some(TaskStatus::Failed),
            "cancelled" => Some(TaskStatus::Cancelled),
            _ => None,
        }
    }

    /// 是否为终态（终态不被迟到的旧事件覆盖，但可被用户显式"继续执行"重启）。
    pub fn is_terminal(&self) -> bool {
        matches!(self, TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Cancelled)
    }
}

/// P3.2 B1：任务在会话记录上的投影（含状态）。task_id 即 session_id。
/// 采用扁平结构（与前端 TaskSummary 对齐），便于列表渲染与分页。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskSummary {
    pub id: String,
    pub title: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub model_id: Option<String>,
    pub goal: String,
    pub status: TaskStatus,
    pub status_reason: Option<String>,
    pub status_updated_at: i64,
    pub active_turn_id: Option<String>,
    pub message_count: i64,
    pub last_message: Option<String>,
}

/// P3.2 B1：任务详情 = 会话投影 + 消息 + 会话配置（展示模型/目录/权限/模式）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskDetail {
    pub summary: TaskSummary,
    pub messages: Vec<MessageRecord>,
    pub config: SessionConfig,
}

/// P3.2 B1：轻量状态查询（供刷新/轮询）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskStatusView {
    pub task_id: String,
    pub status: TaskStatus,
    pub status_reason: Option<String>,
    pub status_updated_at: i64,
    pub active_turn_id: Option<String>,
}

/// P3.2 B2：单条任务活动记录（与前端 `TaskActivity` 对齐）。
///
/// 活动是**追加写**的执行轨迹：谁在什么时候做了什么、结果如何。
/// detail 是压缩后的可读摘要，不含模型逐 Token 输出，也不含凭据。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityRecord {
    /// 活动唯一 id。
    pub id: String,
    /// 所属会话（= task_id）。
    pub session_id: String,
    /// 所属执行轮次；无法归属到具体轮次时为 NULL。
    pub turn_id: Option<String>,
    /// 事件类型（task_started / agent_phase / tool_call_* / approval_* / task_*）。
    pub event_type: String,
    /// 一行标题。
    pub title: String,
    /// 可展开的详情摘要。
    pub detail: String,
    /// 活动状态（info / running / success / error / pending）。
    pub status: String,
    /// 结构化附加信息（工具名、耗时、错误摘要等）。
    #[serde(default)]
    pub metadata: serde_json::Value,
    /// 发生时间（毫秒）。
    pub created_at: i64,
}

/// P3.2 B2：一页活动记录（游标分页）。
///
/// items 按时间**正序**（旧 → 新）；has_more 表示还有更早记录可加载；
/// next_cursor 为加载更早记录时使用的游标。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityPage {
    pub items: Vec<ActivityRecord>,
    pub has_more: bool,
    pub next_cursor: Option<String>,
}

/// P3.2 B3：审批状态机。终态（approved/rejected/cancelled/expired）不可再被改写。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStatus {
    Pending,
    Approved,
    Rejected,
    Cancelled,
    Expired,
}

impl ApprovalStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            ApprovalStatus::Pending => "pending",
            ApprovalStatus::Approved => "approved",
            ApprovalStatus::Rejected => "rejected",
            ApprovalStatus::Cancelled => "cancelled",
            ApprovalStatus::Expired => "expired",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "pending" => Some(ApprovalStatus::Pending),
            "approved" => Some(ApprovalStatus::Approved),
            "rejected" => Some(ApprovalStatus::Rejected),
            "cancelled" => Some(ApprovalStatus::Cancelled),
            "expired" => Some(ApprovalStatus::Expired),
            _ => None,
        }
    }

    pub fn is_terminal(&self) -> bool {
        !matches!(self, ApprovalStatus::Pending)
    }
}

/// P3.2 B3：单条审批记录（权威状态 + 决策 + 请求快照）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalRecord {
    pub approval_id: String,
    pub session_id: String,
    pub turn_id: Option<String>,
    pub tool_name: String,
    /// 审批请求时的载荷快照（工具名/参数/预览/权限域）。
    pub request_payload: serde_json::Value,
    /// 权限范围：write / run。
    pub permission_scope: String,
    pub status: ApprovalStatus,
    /// 用户决策：allow / allow_session / deny / timeout / cancel / restart。
    pub decision: Option<String>,
    pub decision_reason: Option<String>,
    pub requested_at: i64,
    pub decided_at: Option<i64>,
    pub expires_at: i64,
}

/// P3.2 B3：一页审批记录（游标分页）。items 按时间正序（旧 → 新）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalPage {
    pub items: Vec<ApprovalRecord>,
    pub has_more: bool,
    pub next_cursor: Option<String>,
}

/// P3.2 B4：文件变更操作类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileOperation {
    Created,
    Modified,
    Deleted,
    Moved,
    Copied,
}

impl FileOperation {
    pub fn as_str(&self) -> &'static str {
        match self {
            FileOperation::Created => "created",
            FileOperation::Modified => "modified",
            FileOperation::Deleted => "deleted",
            FileOperation::Moved => "moved",
            FileOperation::Copied => "copied",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "created" => Some(FileOperation::Created),
            "modified" => Some(FileOperation::Modified),
            "deleted" => Some(FileOperation::Deleted),
            "moved" => Some(FileOperation::Moved),
            "copied" => Some(FileOperation::Copied),
            _ => None,
        }
    }
}

/// P3.2 B4：变更采集可信度。exact=文件工具精确采集；inferred=快照差异推断。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileChangeConfidence {
    Exact,
    Inferred,
}

impl FileChangeConfidence {
    pub fn as_str(&self) -> &'static str {
        match self {
            FileChangeConfidence::Exact => "exact",
            FileChangeConfidence::Inferred => "inferred",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "exact" => Some(FileChangeConfidence::Exact),
            "inferred" => Some(FileChangeConfidence::Inferred),
            _ => None,
        }
    }
}

/// P3.2 B4：单条文件变更事实记录。
///
/// before_hash / after_hash 为文件内容 SHA-256；None 表示文件不存在（区分于空文件的固定 hash）。
/// hash_error 非空表示当时无法读取/计算 hash（此时文件状态未知，不伪造成不存在）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileChangeRecord {
    pub change_id: String,
    pub session_id: String,
    pub turn_id: Option<String>,
    /// 关联的 Activity id（可选）。
    pub activity_id: Option<String>,
    pub file_path: String,
    /// moved / copied 的源路径。
    pub old_path: Option<String>,
    pub operation: FileOperation,
    /// 采集来源类型：tool / shell / mcp。
    pub source_type: String,
    /// 产生变更的工具名（write_file / apply_patch / run_command / mcp__xxx）。
    pub source_name: String,
    pub before_hash: Option<String>,
    pub after_hash: Option<String>,
    pub confidence: FileChangeConfidence,
    pub hash_error: Option<String>,
    pub created_at: i64,
}

/// P3.2 B4：一页文件变更记录（游标分页）。items 按时间正序（旧 → 新）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileChangePage {
    pub items: Vec<FileChangeRecord>,
    pub has_more: bool,
    pub next_cursor: Option<String>,
}

/// P3.2 B5：差异中的一行（ctx / add / del），行号 1-based，缺失侧为 None。
/// 与前端 `CheckpointDiffLine` 结构一致，可复用现有 `diffView` 渲染逻辑。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileDiffLine {
    pub kind: String,
    pub text: String,
    pub old_line: Option<usize>,
    pub new_line: Option<usize>,
}

/// P3.2 B5：差异中的一个改动块（与 infra::diff::DiffHunk 对齐）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileDiffHunk {
    pub header: String,
    pub old_start: usize,
    pub old_count: usize,
    pub new_start: usize,
    pub new_count: usize,
    pub lines: Vec<FileDiffLine>,
    pub added: usize,
    pub removed: usize,
}

/// P3.2 B5：一条文件变更的差异摘要（不含 hunks，供列表使用）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileDiffSummary {
    pub change_id: String,
    pub turn_id: Option<String>,
    pub file_path: String,
    pub old_path: Option<String>,
    pub operation: FileOperation,
    pub confidence: FileChangeConfidence,
    pub source_name: String,
    /// ready / empty / binary / too_large / read_error / hash_mismatch / no_snapshot。
    pub status: String,
    pub has_content: bool,
    pub added: usize,
    pub removed: usize,
    pub truncated: bool,
    pub before_hash: Option<String>,
    pub after_hash: Option<String>,
    pub note: String,
    pub created_at: i64,
}

/// P3.2 B5：当前工作区文件与「Agent 最后一次写入」Hash 的一致性结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileCurrentState {
    /// matching / changed / missing / no_workspace / read_error。
    pub state: String,
    pub current_hash: Option<String>,
    pub expected_hash: Option<String>,
    pub note: String,
}

/// P3.2 B5：单条变更的完整差异详情（含 hunks 与当前文件一致性）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileDiffDetail {
    pub summary: FileDiffSummary,
    pub hunks: Vec<FileDiffHunk>,
    pub current: FileCurrentState,
}

// ==================== P3.2 B6：安全恢复 ====================

/// P3.2 B6：单文件恢复安全等级（服务端判定，前端只展示）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestoreSafety {
    /// C == A：文件已处于目标状态，无需覆盖。
    AlreadyRestored,
    /// C == B 且 C != A：仍是 Agent 写入状态，可在用户确认后恢复。
    Restorable,
    /// C != A 且 C != B：存在外部修改冲突，默认跳过。
    Conflict,
    /// 缺少可靠的 A 或 B（或路径/类型/快照不安全），默认跳过。
    Skip,
}

impl RestoreSafety {
    pub fn as_str(&self) -> &'static str {
        match self {
            RestoreSafety::AlreadyRestored => "already_restored",
            RestoreSafety::Restorable => "restorable",
            RestoreSafety::Conflict => "conflict",
            RestoreSafety::Skip => "skip",
        }
    }
}

/// P3.2 B6：三方 Hash 比较的输入/结果（A=快照，B=Agent 最近写入，C=当前）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreDecision {
    pub file_path: String,
    pub operation: FileOperation,
    /// A：Checkpoint 快照中该文件的 hash（None=快照中不存在/为空跳过）。
    pub restore_target_hash: Option<String>,
    /// B：Agent 最近一次精确写入后的 after_hash。
    pub after_hash: Option<String>,
    /// C：恢复前实时计算的当前文件 hash。
    pub current_hash: Option<String>,
    pub safety: RestoreSafety,
    /// 人类可读的判定依据（含冲突原因）。
    pub reason: String,
    pub confidence: FileChangeConfidence,
    /// 该决策是否可以进入用户确认后的恢复列表。
    pub can_restore: bool,
}

/// P3.2 B6：恢复预览结果（只读，不修改任何文件）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestorePreview {
    pub task_id: String,
    pub checkpoint_id: String,
    /// 检查点是否被截断（truncated 时禁止依赖删除快照外文件的操作）。
    pub checkpoint_truncated: bool,
    pub created_at_ms: i64,
    pub decisions: Vec<RestoreDecision>,
    /// 各安全等级计数，便于前端汇总。
    pub restorable_count: usize,
    pub already_restored_count: usize,
    pub conflict_count: usize,
    pub skipped_count: usize,
    /// 执行恢复时必须携带的预览凭据（防预览/执行之间的 TOCTOU 需要重算）。
    pub note: String,
}

/// P3.2 B6：单文件恢复执行结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreFileResult {
    pub file_path: String,
    pub restore_status: String,
    pub original_current_hash: Option<String>,
    pub target_hash: Option<String>,
    pub restored_hash: Option<String>,
    pub conflict_reason: String,
    pub confidence: FileChangeConfidence,
    /// 执行阶段重新校验后是否被阻止（预览后又变化 / 类型 / 符号链接等）。
    pub blocked: bool,
}

/// P3.2 B6：一次恢复操作的完整结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreExecution {
    pub restore_id: String,
    pub task_id: String,
    pub checkpoint_id: String,
    pub created_at_ms: i64,
    pub results: Vec<RestoreFileResult>,
    pub restored_count: usize,
    pub skipped_count: usize,
    pub conflict_count: usize,
    pub failed_count: usize,
    /// 是否存在部分失败（前端据此显示「部分失败」而非整体成功）。
    pub partial_failure: bool,
}

/// P3.2 B6：持久化的单文件恢复记录。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreRecord {
    pub id: String,
    pub restore_id: String,
    pub session_id: String,
    pub checkpoint_id: String,
    pub file_path: String,
    pub original_current_hash: Option<String>,
    pub target_hash: Option<String>,
    pub restored_hash: Option<String>,
    pub restore_status: String,
    pub conflict_reason: String,
    pub confidence: FileChangeConfidence,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionConfig {
    /// true = 生成参数跟随全局；false = 使用本会话的覆盖值。
    pub use_global: bool,
    pub temperature: f32,
    pub top_p: f32,
    pub max_tokens: u32,
    /// 会话级 num_ctx；0 = 跟随全局。
    #[serde(default)]
    pub num_ctx: u32,
    /// 会话级行为模式；空串 = 跟随全局。
    #[serde(default)]
    pub behavior_mode: String,
    pub system_prompt: String,
    /// 思考等级：off/low/medium/high（空串 = 跟随全局）。
    #[serde(default)]
    pub reasoning_effort: String,
    /// 本会话偏好的模型 id（null = 跟随当前引擎模型）。
    pub model_id: Option<String>,
    /// 本地工作区根目录（空串 = 未选择）。
    #[serde(default)]
    pub workspace_path: String,
    /// 本会话当前使用的 git worktree 任务名（空串 = 使用原工作区）。
    #[serde(default)]
    pub active_worktree: String,
    /// 是否允许模型使用工作区工具（Agent 模式）。
    #[serde(default)]
    pub agent_mode: bool,
    /// 工作区权限：read=只读 / edit=可改写文件 / full=可改写并执行命令。
    #[serde(default = "default_agent_permission")]
    pub agent_permission: String,
    /// 自动批准工具操作：开启后写文件/执行命令不再逐次确认。
    #[serde(default)]
    pub agent_auto_approve: bool,

    // ---- 可拓展采样参数：None / 空 = 跟随全局；Some = 会话级覆盖 ----
    #[serde(default)]
    pub top_k: Option<u32>,
    /// min_p：相对于最高概率的采样阈值；None = 跟随全局/模型默认。
    #[serde(default)]
    pub min_p: Option<f32>,
    #[serde(default)]
    pub presence_penalty: Option<f32>,
    #[serde(default)]
    pub frequency_penalty: Option<f32>,
    #[serde(default)]
    pub repeat_penalty: Option<f32>,
    #[serde(default)]
    pub seed: Option<i64>,
    #[serde(default)]
    pub stop: Vec<String>,
    /// 可拓展逃生舱：任意额外请求体字段（JSON 对象字符串），会话级覆盖。
    #[serde(default)]
    pub extra_body_json: String,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            use_global: true,
            temperature: 0.7,
            top_p: 0.95,
            max_tokens: 4096,
            num_ctx: 0,
            behavior_mode: String::new(),
            system_prompt: String::new(),
            reasoning_effort: String::new(),
            model_id: None,
            workspace_path: String::new(),
            active_worktree: String::new(),
            agent_mode: false,
            agent_permission: default_agent_permission(),
            agent_auto_approve: false,
            top_k: None,
            min_p: None,
            presence_penalty: None,
            frequency_penalty: None,
            repeat_penalty: None,
            seed: None,
            stop: Vec::new(),
            extra_body_json: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummary {
    #[serde(flatten)]
    pub session: SessionRecord,
    pub message_count: i64,
    pub last_message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageRecord {
    pub id: String,
    pub session_id: String,
    pub role: String,
    pub content: String,
    pub token_count: Option<i64>,
    pub created_at: i64,
    pub tool_calls_json: Option<String>,
    pub thinking: Option<String>,
    /// 随该消息发送的视觉图片（data URL）。用于历史会话回看。
    #[serde(default)]
    pub images_json: Option<String>,
    /// 随该消息发送的文件/文件夹附件 id；旧消息为 None。
    #[serde(default)]
    pub attachment_ids_json: Option<String>,
    /// 本条助手回复实际使用的模型显示名；用户消息为 None。
    /// serde default 兼容旧记录（迁移前无此字段）。
    #[serde(default)]
    pub model: Option<String>,
    /// 这一轮从提问到回答结束的总耗时（毫秒，含工具调用）；旧消息为 None。
    #[serde(default)]
    pub elapsed_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionDetail {
    pub session: SessionRecord,
    pub messages: Vec<MessageRecord>,
}

/// 会话上下文压缩摘要（存于 kv：`session.summary:<session_id>`）。
///
/// 非破坏性设计：数据库里的原始消息一条不删，只把 `cutoff_at` 之前的消息
/// 从「发给模型的上下文」中换成这段摘要，用户回看会话仍是完整记录。
/// 摘要格式版本：1 = P1 之前的历史摘要；2 = 含工具轮次、按窗口预算截断的摘要。
pub const CHAT_SUMMARY_VERSION: u32 = 2;

fn legacy_chat_summary_version() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatSummaryRecord {
    pub summary: String,
    /// 摘要覆盖到的时间点（毫秒）；`created_at <= cutoff_at` 的消息不再发给模型。
    pub cutoff_at: i64,
    /// 被摘要覆盖的消息条数（仅用于 UI 展示）。
    pub compressed_count: i64,
    pub updated_at: i64,
    /// 摘要格式版本。旧记录缺省反序列化为 1，重开会话不会丢失。
    #[serde(default = "legacy_chat_summary_version")]
    pub version: u32,
}

impl Default for ChatSummaryRecord {
    fn default() -> Self {
        Self {
            summary: String::new(),
            cutoff_at: 0,
            compressed_count: 0,
            updated_at: 0,
            version: CHAT_SUMMARY_VERSION,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRecord {
    pub id: String,
    pub source: String,
    pub path: Option<String>,
    pub quant: Option<String>,
    pub params_b: Option<f64>,
    pub format: String,
    pub size_bytes: Option<i64>,
    pub sha256: Option<String>,
    pub added_at: i64,
    pub name: String,
    /// 同目录存在配套 mmproj 投影文件。仅用于展示，不参与能力判定。
    #[serde(default)]
    pub has_projector: bool,
    /// 完整仓库名（org/repo），用于让用户认出模型来自谁。
    #[serde(default)]
    pub repo: Option<String>,
    /// 用户最初粘贴/点击下载的原始地址；缺失时 UI 可按仓库生成规范地址。
    #[serde(default)]
    pub origin_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentRecord {
    pub id: String,
    pub session_id: String,
    pub name: String,
    pub path: String,
    pub mime: String,
    pub size_bytes: i64,
    pub created_at: i64,
    pub chunk_count: i64,
}

/// 资料库条目：应用自己保存的一份文档副本，跨会话复用。
///
/// 与会话附件的区别：会话附件绑定某个会话（会话删除即消失），
/// 资料库条目独立存在，只在「引用」时才把副本索引进当前会话。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryItem {
    pub id: String,
    /// 展示用文件名（导入时的原名）。
    pub name: String,
    /// 应用数据目录内的副本绝对路径。
    pub path: String,
    pub mime: String,
    pub size_bytes: i64,
    /// 导入前的原始路径，仅供追溯。
    pub source: String,
    pub created_at: i64,
}

/// 用户自定义快捷提示词：显示标签 + 点击后填入输入框的内容。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuickPrompt {
    pub id: String,
    pub label: String,
    pub prompt: String,
}

/// 默认快捷提示词（首次启动 / 旧配置无该字段时使用）。
fn default_quick_prompts() -> Vec<QuickPrompt> {
    vec![
        QuickPrompt {
            id: "code-review".into(),
            label: "代码审查".into(),
            prompt: "请审查下面这段代码，指出潜在的 bug、性能问题和改进建议，并给出修改后的版本：\n\n".into(),
        },
        QuickPrompt {
            id: "doc-summary".into(),
            label: "文档总结".into(),
            prompt: "请总结我添加的文档，用要点列出核心结论、关键数据和待办事项。".into(),
        },
        QuickPrompt {
            id: "task-planning".into(),
            label: "任务规划".into(),
            prompt: "把下面的需求拆解成可执行的开发步骤，标注每步的产出、依赖和风险：\n\n".into(),
        },
        QuickPrompt {
            id: "translate-polish".into(),
            label: "翻译润色".into(),
            prompt: "请把下面的内容翻译成自然流畅的中文，保持原意和语气：\n\n".into(),
        },
        QuickPrompt {
            id: "explain-concept".into(),
            label: "解释概念".into(),
            prompt: "用一个生活化的类比解释下面的概念，然后给出精确定义和适用边界：\n\n".into(),
        },
    ]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    pub temperature: f32,
    pub top_p: f32,
    pub max_tokens: u32,
    /// 上下文窗口长度（num_ctx）。0 = 不发送，沿用模型默认。
    #[serde(default)]
    pub num_ctx: u32,
    /// 行为模式：native=原生默认（不注入、不覆盖），custom=自定义参数生效。
    #[serde(default = "default_behavior_mode")]
    pub behavior_mode: String,
    pub system_prompt: String,
    /// 思考等级：off / low / medium / high。
    #[serde(default = "default_reasoning_effort")]
    pub reasoning_effort: String,
    pub launch_at_login: bool,
    pub auto_recommend: bool,
    pub rag_enabled: bool,
    pub embedding_model: String,
    pub active_model_id: Option<String>,
    /// 引擎空闲多少分钟后自动卸载（0 = 永不）。
    /// 自用默认 15 分钟：开箱即用即省内存；需要常驻可显式选「从不」。
    #[serde(default = "default_idle_timeout_minutes")]
    pub idle_timeout_minutes: u32,
    /// 在线模型目录来源。
    #[serde(default = "default_catalog_source")]
    pub catalog_source: String,
    /// 用户自定义快捷提示词（可增删改查、拖动排序）。
    #[serde(default = "default_quick_prompts")]
    pub quick_prompts: Vec<QuickPrompt>,
    /// 自定义模型根目录（空串 = 使用默认的 ~/.foru/models）。
    /// 下载与本地扫描都走这里；切换后无需移动文件，重新扫描即可。
    #[serde(default)]
    pub models_dir: String,
    /// 思考总开关（对所有支持思考的模型生效，含原生模式）。
    /// 关闭时无论行为模式/思考等级如何，都强制向后端发送关闭思考的参数。
    #[serde(default = "default_thinking_enabled")]
    pub thinking_enabled: bool,
    /// 极速模式（实验性）：加大 llama.cpp 的 batch / ubatch 并尝试 --no-mmap，
    /// 尽量压榨吐字速度。内存占用更高，加载失败会自动回退标准参数。
    #[serde(default)]
    pub turbo_mode: bool,
    /// llama.cpp 权重加载模式：auto / mmap / none / mlock / mmap+mlock / dio。
    /// auto 与 mmap 允许操作系统按需换页，权重大于物理内存时也能加载。
    #[serde(default = "default_llama_load_mode")]
    pub llama_load_mode: String,
    /// llama.cpp 张量懒加载：auto / on / off；on 只在 mmap 模式下生效。
    #[serde(default = "default_llama_lazy_mode")]
    pub llama_lazy_mode: String,
    /// 卸载到 GPU/Metal 的层数；0 = 纯 CPU，99 = 全部（默认）。
    #[serde(default = "default_llama_gpu_layers")]
    pub llama_gpu_layers: i32,
    /// -ot 张量缓冲覆盖（如 `per_layer_token_embd=CPU`），留空表示不覆盖。
    #[serde(default)]
    pub llama_tensor_overrides: String,
    /// --n-cpu-moe：MoE 模型留在 CPU 的专家层数（Qwen4-35B 等 16GB 运行的关键参数）。
    /// 0 = 不指定，交给 llama.cpp 自动；仅对 MoE 模型有意义。
    #[serde(default)]
    pub llama_n_cpu_moe: i32,
    /// 附加 llama-server 启动参数（如 `--temp 1.0 --min-p 0.01`）。
    #[serde(default)]
    pub llama_extra_args: String,
    /// 内置联网搜索总开关。开启后向模型注入 web_search 工具，模型可自行决定是否调用。
    #[serde(default)]
    pub search_enabled: bool,
    /// 搜索来源：bing（必应中国，默认，国内可直连）/ duckduckgo / baidu。
    #[serde(default = "default_search_provider")]
    pub search_provider: String,
    /// 单次搜索注入的条数（1-10）。
    #[serde(default = "default_search_result_count")]
    pub search_result_count: u32,
    /// 发送给模型的最近会话消息数。更短 = 更少 prefill、更低首字延迟。
    /// 默认 20（原来硬编码 60）；仅在需要超长上下文时调高。
    #[serde(default = "default_context_messages")]
    pub context_messages: u32,
    /// Agent 单轮最多工具调用轮次（含读写/搜索/命令）。
    #[serde(default = "default_agent_max_rounds")]
    pub agent_max_rounds: u32,
    /// 单次读取文件的上限（KB）。
    #[serde(default = "default_agent_max_read_kb")]
    pub agent_max_read_kb: u32,
    /// run_command 的单条命令超时（秒）。
    #[serde(default = "default_agent_shell_timeout_secs")]
    pub agent_shell_timeout_secs: u32,
    /// 工作区清单最多收录的文件数（超出截断，可用工具继续浏览）。
    #[serde(default = "default_agent_max_index_files")]
    pub agent_max_index_files: u32,
    /// 等待用户确认写文件/执行命令的超时时间（秒）；超时视为拒绝。
    #[serde(default = "default_agent_approval_timeout_secs")]
    pub agent_approval_timeout_secs: u32,
    /// 追加忽略的目录名（逗号分隔），与内置忽略表合并。
    #[serde(default)]
    pub agent_excluded_dirs: String,
    /// 「提交前检查」默认运行的测试命令，例如 `pnpm test`；留空则让用户手动填写。
    #[serde(default)]
    pub agent_test_command: String,
    /// 写操作后自动运行项目诊断（cargo check / tsc），把新增错误注入下一轮。
    /// 只有工作区权限允许执行命令时才生效。
    #[serde(default = "default_agent_auto_diagnose")]
    pub agent_auto_diagnose: bool,
    /// 回合首次写操作前自动建立工作区检查点，可在时间线里整体回退。
    #[serde(default = "default_agent_auto_checkpoint")]
    pub agent_auto_checkpoint: bool,
    /// 无原生 tool calling 的本地模型是否启用应用内置文本工具协议。
    /// 默认开启：用 `<tool_call>` 文本块驱动与原生工具一致的审批/诊断/回灌闭环。
    #[serde(default = "default_agent_builtin_tools")]
    pub agent_builtin_tools: bool,
    /// 自动诊断使用的命令；留空 = 按项目类型自动检测（Cargo.toml / tsconfig.json / go.mod）。
    #[serde(default)]
    pub agent_diagnose_command: String,
    /// 子智能体使用的服务商 id（与 agent_subagent_model 同时非空才生效）。
    /// 留空 = 子智能体跟随主对话模型，不额外构造适配器。
    #[serde(default)]
    pub agent_subagent_provider: String,
    /// 子智能体的模型名（走上面外部服务的 OpenAI 兼容协议 / Ollama 协议）。
    #[serde(default)]
    pub agent_subagent_model: String,
    /// 同时进行的下载任务数（1-8）。
    #[serde(default = "default_download_concurrency")]
    pub download_concurrency: u32,
    /// 下载限速（KB/s，0 = 不限速）；所有任务共享这一份带宽预算。
    #[serde(default)]
    pub download_rate_limit_kbps: u32,
    /// 重启后自动续传上次未完成的下载。
    #[serde(default = "default_download_auto_resume")]
    pub download_auto_resume: bool,
    /// 对外 OpenAI 兼容 API 服务开关（仅监听 127.0.0.1）。
    #[serde(default)]
    pub api_enabled: bool,
    /// API 监听端口。变更即重启监听。
    #[serde(default = "default_api_port")]
    pub api_port: u16,
    /// Bearer 令牌。开启服务且为空时自动生成一次，之后保持稳定供外部客户端配置。
    #[serde(default)]
    pub api_key: String,
    /// 点击窗口关闭按钮（红叉）的行为：
    /// hide = 隐藏窗口到 Dock（进程保留，点 Dock 图标可恢复）；quit = 完全退出程序。
    #[serde(default = "default_close_action")]
    pub close_action: String,

    // ---- 可拓展采样参数：0/None/空 = 不覆盖模型默认（由 behavior_mode 决定是否发送）----
    /// top_k：每步从概率最高的 k 个候选中采样。0 = 不覆盖。
    #[serde(default)]
    pub top_k: u32,
    /// min_p：每步按最高概率的相对阈值过滤候选；0 = 不覆盖（0.0 需显式传 null）。
    #[serde(default)]
    pub min_p: Option<f32>,
    /// presence_penalty：按"是否已出现过"惩罚重复主题（-2.0 ~ 2.0）。NaN/极值由 UI 约束。
    /// 用 Option 与 0 区分：None = 不覆盖；Some(0) = 显式发送 0。
    #[serde(default)]
    pub presence_penalty: Option<f32>,
    #[serde(default)]
    pub frequency_penalty: Option<f32>,
    /// repeat_penalty：Ollama 原生重复惩罚；0 = 不覆盖。
    #[serde(default)]
    pub repeat_penalty: Option<f32>,
    /// 随机种子：0 = 不覆盖（让后端随机）。
    #[serde(default)]
    pub seed: u64,
    /// 停止序列（命中即结束生成）。空 = 不覆盖。
    #[serde(default)]
    pub stop: Vec<String>,
    /// 可拓展逃生舱：任意额外请求体字段（JSON 对象字符串），深合并进最终 body。
    /// 用于透传本应用未内置的新参数，无需升级应用。非法 JSON 会被忽略并提示。
    #[serde(default)]
    pub extra_body_json: String,
}

fn default_catalog_source() -> String {
    "both".to_string()
}

fn default_reasoning_effort() -> String {
    "high".to_string()
}

/// 行为模式默认值为「原生默认」：
/// 不改模型行为、不注入 system prompt、不覆盖采样参数、不注入工具，
/// 让客户端与终端 `ollama run` 使用同一套模型/后端默认配置。
fn default_behavior_mode() -> String {
    "native".to_string()
}

fn default_idle_timeout_minutes() -> u32 {
    0
}

/// 思考总开关默认开启，配合默认思考等级「高」。
///
/// 历史：曾默认关闭以换取快速首字（实测思考模型不发 think=false 时首字可达 44 秒）。
/// 现在产品默认要走深度思考：出厂值与一次性迁移都改为开启，用户想要快响应可自行关闭。
fn default_thinking_enabled() -> bool {
    true
}

fn default_search_provider() -> String {
    "bing".to_string()
}

fn default_search_result_count() -> u32 {
    5
}

fn default_context_messages() -> u32 {
    20
}

fn default_llama_load_mode() -> String {
    "auto".to_string()
}

fn default_llama_lazy_mode() -> String {
    "auto".to_string()
}

fn default_llama_gpu_layers() -> i32 {
    99
}

fn default_api_port() -> u16 {
    crate::api_server::DEFAULT_API_PORT
}

/// 工作区默认权限：可改写文件但不执行命令（命令需要用户显式升到 full）。
fn default_agent_permission() -> String {
    "edit".to_string()
}

fn default_agent_max_rounds() -> u32 {
    // 6 轮常常不够「读 → 搜 → 改 → 测试 → 修复 → 复测」的完整闭环，
    // 默认给 10 轮；上限 24 由设置页与执行侧共同约束。
    10
}

fn default_agent_auto_checkpoint() -> bool {
    true
}

fn default_agent_max_read_kb() -> u32 {
    256
}

fn default_agent_shell_timeout_secs() -> u32 {
    60
}

fn default_agent_max_index_files() -> u32 {
    400
}

fn default_agent_approval_timeout_secs() -> u32 {
    300
}

/// 写操作后自动诊断默认开启：编码任务最常见的失败是「改完没验证」，
/// 自动诊断能把「哪一行还错」直接喂给下一轮，比让模型自己想起来跑检查更可靠。
fn default_agent_auto_diagnose() -> bool {
    true
}

/// 内置文本工具协议默认开启：本地模型普遍没有原生 tools 字段，关掉它等于
/// 让 Agent 模式在多数机器上只能看文件、不能改文件。
fn default_agent_builtin_tools() -> bool {
    true
}

/// 默认同时下载 3 个任务：单文件中大模型通常已能吃满带宽，
/// 更少会让「批量下载」排队过久，更多反而互相抢带宽。
fn default_download_concurrency() -> u32 {
    3
}

fn default_download_auto_resume() -> bool {
    true
}

/// 默认关闭行为：隐藏到 Dock。保持现有体验（点红叉不退出，Dock 图标保留）。
fn default_close_action() -> String {
    "hide".to_string()
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            // 注意：这些值仅在 behavior_mode=custom 时作为"用户自定义"发送到模型。
            // 原生默认模式下它们是设置界面的备选值，不会写入请求体，
            // 因此 UI 默认值 ≠ 实际请求默认值（修复质量差异的关键）。
            temperature: 0.7,
            top_p: 0.95,
            max_tokens: 4096,
            num_ctx: 0,
            behavior_mode: default_behavior_mode(),
            system_prompt: DEFAULT_SYSTEM_PROMPT.to_string(),
            auto_recommend: true,
            reasoning_effort: "auto".to_string(),
            launch_at_login: false,
            rag_enabled: true,
            embedding_model: "nomic-embed-text".to_string(),
            active_model_id: None,
            idle_timeout_minutes: 0,
            catalog_source: "both".to_string(),
            quick_prompts: default_quick_prompts(),
            models_dir: String::new(),
            thinking_enabled: default_thinking_enabled(),
            turbo_mode: false,
            llama_load_mode: default_llama_load_mode(),
            llama_lazy_mode: default_llama_lazy_mode(),
            llama_gpu_layers: default_llama_gpu_layers(),
            llama_tensor_overrides: String::new(),
            llama_n_cpu_moe: 0,
            llama_extra_args: String::new(),
            search_enabled: false,
            search_provider: default_search_provider(),
            search_result_count: default_search_result_count(),
            context_messages: default_context_messages(),
            agent_max_rounds: default_agent_max_rounds(),
            agent_max_read_kb: default_agent_max_read_kb(),
            agent_shell_timeout_secs: default_agent_shell_timeout_secs(),
            agent_max_index_files: default_agent_max_index_files(),
            agent_approval_timeout_secs: default_agent_approval_timeout_secs(),
            agent_excluded_dirs: String::new(),
            agent_test_command: String::new(),
            agent_auto_diagnose: default_agent_auto_diagnose(),
            agent_auto_checkpoint: default_agent_auto_checkpoint(),
            agent_builtin_tools: default_agent_builtin_tools(),
            agent_diagnose_command: String::new(),
            agent_subagent_provider: String::new(),
            agent_subagent_model: String::new(),
            download_concurrency: default_download_concurrency(),
            download_rate_limit_kbps: 0,
            download_auto_resume: default_download_auto_resume(),
            api_enabled: false,
            api_port: default_api_port(),
            api_key: String::new(),
            close_action: default_close_action(),
            top_k: 0,
            min_p: None,
            presence_penalty: None,
            frequency_penalty: None,
            repeat_penalty: None,
            seed: 0,
            stop: Vec::new(),
            extra_body_json: String::new(),
        }
    }
}

/// 在线目录搜索结果（Hugging Face / ModelScope 统一结构）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OnlineModel {
    pub id: String,
    pub name: String,
    pub repo: String,
    pub source: String,
    pub params_b: Option<f64>,
    pub likes: Option<i64>,
    pub downloads: Option<i64>,
    pub updated_at: Option<String>,
    pub tags: Vec<String>,
    pub file: Option<String>,
}

/// 模型在本机的运行难度评估（类似 LM Studio 的 Fits / Tight / Won't fit）。
///
/// 在解析阶段基于「模型权重体积 vs 本机内存」给出预估，只用于展示，
/// 不替代加载时的 `platform::evaluate_load`（后者才是真正的准入判定）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FitAssessment {
    /// easy / comfortable / tight / impossible / unknown。
    pub level: String,
    /// 简短标签，如「轻松运行」。
    pub label: String,
    /// 面向用户的说明，含内存估算数字。
    pub detail: String,
    /// 估算的运行时内存需求（字节）；未知为 0。
    pub required_bytes: u64,
    /// 参与估算的权重体积（字节）；未知为 0。
    pub weight_bytes: u64,
}

/// 解析结果里单个仓库文件的说明：它是什么、做什么用、能不能单独运行。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoFileDetail {
    pub path: String,
    pub size_bytes: Option<u64>,
    pub role: FileRole,
    /// 角色标签（如「MTP / 草稿权重」），可直接展示。
    pub label: String,
    /// 这个文件是做什么用的，一句话说明。
    pub detail: String,
    /// 能否作为模型直接加载运行。
    pub runnable: bool,
    /// 是否为本软件推荐下载的文件（同类里通常只有一个）。
    #[serde(default)]
    pub recommended: bool,
}

/// 粘贴模型链接后的解析结果：来源、仓库、具体文件与下载格式。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedModel {
    pub source: String,
    pub repo: String,
    pub revision: String,
    /// 具体权重文件（tree 页面时为 None）。
    pub file: Option<String>,
    /// 该仓库检测到的可选变体（用于让用户在多个变体间选择）。
    /// GGUF 分片集只占一项：files[i] 是首片，实际需要下载的全部文件见 file_groups[i]。
    pub files: Vec<String>,
    /// 与 files 一一对应的实际仓库文件列表。单文件变体只有一项，
    /// 分片变体包含 `-0000N-of-` 的所有分片。
    #[serde(default)]
    pub file_groups: Vec<Vec<String>>,
    /// 与 files 一一对应的变体总体积（分片集为所有分片之和）；平台未提供时为 None。
    #[serde(default)]
    pub file_sizes: Vec<Option<u64>>,
    /// 与 files 一一对应的运行难度评估；体积未知时为 unknown 等级。
    #[serde(default)]
    pub fitness: Vec<FitAssessment>,
    /// 仓库全部文件及其用途说明：包含 MTP、配置、分词器等不会作为模型运行的文件。
    #[serde(default)]
    pub file_details: Vec<RepoFileDetail>,
    /// gguf / mlx / unknown。
    pub format: String,
    /// 是否可加载：格式是否被本机引擎支持。
    pub supported: bool,
    /// 不支持或需要注意的原因（可直接展示）。
    pub reason: String,
    /// 下载建议：推荐哪个文件、为什么（可直接展示）；无建议时为 None。
    #[serde(default)]
    pub recommendation: Option<String>,
    /// 未知平台的文件直链（含签名 query）。有值时下载直接走此 URL。
    pub direct_url: Option<String>,
    /// 用户粘贴的是 hf-mirror 链接：下载阶段优先镜像。
    #[serde(default)]
    pub prefer_mirror: bool,
    /// 用户最初粘贴的原始地址，下载完成后随模型一起保存。
    #[serde(default)]
    pub origin_url: Option<String>,
}

/// 外部服务（Ollama / LM Studio）安装与运行状态。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceStatus {
    pub kind: String,
    pub installed: bool,
    pub running: bool,
    pub launch_hint: Option<String>,
    /// 停止服务时的结果提示（例如驻留模型卸载失败）。
    #[serde(default)]
    pub message: Option<String>,
}

/// 模型服务商配置：内置预设 + 用户自定义（OpenAI 兼容 / Ollama 协议）。
/// 用户可一键拉取该服务商本地部署的模型，并可配置在应用内启动/停止服务。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConfig {
    pub id: String,
    pub name: String,
    /// 预设标识：ollama / lmstudio / vllm / llamacpp / localai / jan / custom …
    pub preset: String,
    /// 协议：openai（/v1/chat/completions）或 ollama（/api/chat）。
    pub protocol: String,
    pub base_url: String,
    pub api_key: String,
    /// 拉取模型列表的路径（相对 base_url）。
    pub models_path: String,
    /// 健康检查路径（相对 base_url）。
    pub health_path: String,
    /// 应用内启动服务的命令（如 `ollama serve`）；留空表示外部管理。
    pub start_cmd: String,
    /// 应用内停止服务的命令；留空表示只终止本应用启动的进程。
    pub stop_cmd: String,
    /// 是否为内置预设（内置项不可删除，但可覆盖配置）。
    pub builtin: bool,
    /// 用户是否实际添加或配置过；未使用的内置预设不应出现在模型库主列表。
    #[serde(default)]
    pub configured: bool,
    /// 数据库是否登记过该服务商的凭据引用（只读元数据，不含明文）。
    /// 前端的自动轮询据此跳过需要凭据的条目，避免后台访问 Keychain。
    #[serde(default)]
    pub has_secret: bool,
    pub created_at: i64,
}

/// 自定义服务商服务的运行状态。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderServiceStatus {
    pub id: String,
    pub running: bool,
    /// 是否有可执行的启动命令（没有则说明需用户自行启动）。
    pub can_start: bool,
    /// 本应用是否持有该服务的进程（可精确停止）。
    pub owned: bool,
    /// 本机是否安装了该服务（CLI 或桌面 App），用于把「本地已有」置顶。
    #[serde(default)]
    pub installed: bool,
    /// 该服务商是否已拉取到可加载的模型（前端维护，后端默认 false）。
    #[serde(default)]
    pub models_loaded: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BootState {
    pub crash_recovered: bool,
    pub recovered_message_count: i64,
    pub recovered_draft: Option<String>,
    pub onboarding_done: bool,
    pub active_model_id: Option<String>,
    pub open_session_id: Option<String>,
}

/// 运行时中心的网络与版本配置。存在 SQLite KV（key = `runtime.config`），
/// 同时在 registry 里缓存一份，避免每次启动模型都读库。
///
/// 默认 `pipIndex = auto` 同时给官方 PyPI 与清华源，国内外都能装上；
/// `githubProxy` 为空表示直连，填写后作为 GitHub 下载失败时的兜底前缀。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeConfig {
    /// auto | official | tsinghua | aliyun | custom
    #[serde(default = "default_pip_index")]
    pub pip_index: String,
    #[serde(default)]
    pub pip_custom: String,
    #[serde(default)]
    pub github_proxy: String,
    #[serde(default)]
    pub hf_prefer_mirror: bool,
    /// ModelScope 站点地址（如 https://www.modelscope.cn 或私有镜像/代理站）。
    /// 留空走官方；在线搜索、仓库列举与 ModelScope 下载直链都会跟随该地址。
    #[serde(default)]
    pub modelscope_base: String,
    /// 在线目录搜索/解析用的 HTTP/SOCKS 代理（如 http://127.0.0.1:7890）。
    /// 留空直连；填写后目录请求经该代理发出。
    #[serde(default)]
    pub catalog_proxy: String,
    #[serde(default = "default_mistralrs_version")]
    pub mistralrs_version: String,
    #[serde(default)]
    pub mlx_version: String,
    /// mlx-vlm 版本锁定。留空表示跟随内置下限（`MLX_VLM_VERSION`）；
    /// 填 GitHub 分支地址可安装尚未发版的新架构支持。
    #[serde(default = "default_mlx_vlm_version")]
    pub mlx_vlm_version: String,
    #[serde(default = "default_onnx_version")]
    pub onnx_version: String,
    #[serde(default)]
    pub auto_check: bool,
    #[serde(default)]
    pub last_check_at: String,
}

/// 某个模型架构（model_type）在本机 MLX 运行时里的支持情况。
///
/// 用途：让用户在「运行时中心」直接查「我这个模型能不能跑、用哪个后端」，
/// 不必等到加载失败才看报错，也不必改代码。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchSupport {
    /// config.json 里的 model_type（已按 mlx-lm 别名表归一后的模块名）。
    pub model_type: String,
    /// mlx-lm 是否实现了该架构。
    pub mlx_lm: bool,
    /// mlx-vlm 是否实现了该架构。
    pub mlx_vlm: bool,
    /// 实际承载该架构的后端：mlx-lm / mlx-vlm / 未支持。
    pub backend: String,
    /// 该架构只有 mlx-vlm 有实现（mlx-lm 缺），需要 mlx-vlm 0.8.4+ 才有。
    pub vlm_only: bool,
}

fn default_pip_index() -> String {
    "auto".into()
}
fn default_mistralrs_version() -> String {
    crate::constants::MISTRALRS_VERSION.into()
}
fn default_onnx_version() -> String {
    crate::constants::ONNX_GENAI_VERSION.into()
}
fn default_mlx_vlm_version() -> String {
    crate::constants::MLX_VLM_VERSION.into()
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            pip_index: default_pip_index(),
            pip_custom: String::new(),
            github_proxy: String::new(),
            hf_prefer_mirror: false,
            modelscope_base: String::new(),
            catalog_proxy: String::new(),
            mistralrs_version: default_mistralrs_version(),
            mlx_version: String::new(),
            mlx_vlm_version: default_mlx_vlm_version(),
            onnx_version: default_onnx_version(),
            auto_check: false,
            last_check_at: String::new(),
        }
    }
}

/// 单个运行时在界面上的展示状态。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeInfo {
    /// llamacpp | mlx | mlx-vlm | mistralrs | onnx | ollama
    pub id: String,
    pub name: String,
    /// bundled（随应用内置） | python（自动安装到数据目录） | external（外部服务）
    pub kind: String,
    pub installed: bool,
    pub version: String,
    pub latest: String,
    pub path: String,
    pub size_bytes: u64,
    /// 安装失败、版本不兼容等需要用户知道的信息。
    pub note: String,
    /// 是否可以由应用内一键安装/更新（llama.cpp 需外部安装）。
    pub can_install: bool,
    /// 外部服务的安装方式（homebrew | standalone | unknown），其余运行时为空串。
    pub install_method: String,
}

/// 运行时中心「可安装版本」的一个候选项。
/// 由 GitHub releases.atom 实时解析而来，不再写死在前端。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeVersionOption {
    /// 发布 tag，如 `b13359`。
    pub version: String,
    /// 纯数字构建号，用于排序与「支持新模型」门槛判断。
    pub build: u64,
    /// 发布日期（YYYY-MM-DD），来自 atom 的 <updated>。
    pub released_at: String,
}

/// 运行时安装进度事件：让「点安装后只有转圈」变成可见的阶段 + 百分比。
/// 结构与 DownloadEvent 一致：tag=event / content=data / 字段 camelCase。
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "event", content = "data", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum RuntimeInstallEvent {
    /// 已确定版本、准备开始下载。
    Starting { runtime_id: String, version: String, message: String },
    /// 下载 / 解压 / 安装阶段推进。total 为 0 时前端只显示阶段不显示百分比。
    Progress {
        runtime_id: String,
        phase: String,
        received: u64,
        total: u64,
        percent: f64,
        speed_bps: f64,
        /// 当前阶段的文字说明（pip 真实输出 / 阶段描述），可为空。
        #[serde(default, skip_serializing_if = "String::is_empty")]
        message: String,
    },
    /// 安装完成。
    Done { runtime_id: String, version: String },
    /// 安装失败（前端据此结束转圈并显示原因）。
    Failed { runtime_id: String, message: String },
}

/// 外部服务连通性探测结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceProbeResult {
    pub id: String,
    pub reachable: bool,
    pub model_count: i64,
    /** 运行中服务回报的版本（如 Ollama /api/version），读不到时为空串。 */
    pub version: String,
    pub message: String,
}
