//! 统一错误类型：跨 IPC 序列化且不丢上下文（§M0.2）。

use serde::ser::{Serialize, SerializeStruct, Serializer};

pub type AppResult<T> = Result<T, AppError>;

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("IO 错误: {0}")]
    Io(String),
    #[error("数据库错误: {0}")]
    Db(String),
    #[error("网络错误: {0}")]
    Http(String),
    #[error("引擎错误: {0}")]
    Engine(String),
    #[error("配置错误: {0}")]
    Config(String),
    /// 凭据/系统钥匙串错误。携带结构化错误码（not_found /
    /// backend_unavailable / permission_denied / corrupted /
    /// invalid_reference / storage_error），调用方据此区分处理，
    /// 仅 not_found 允许按业务规则触发「首次生成」。
    #[error("凭据错误: {0}")]
    Secret(String),
    /// 用户对一次敏感凭据操作未授权 / 拒绝授权（P1.1-D F-1）。
    /// 与 Secret 的 permission_denied（系统钥匙串拒绝）区分：这里是应用层的
    /// 原生对话框确认结果，前端可据此给出明确提示，且绝不自动重试。
    #[error("操作未授权: {0}")]
    PermissionDenied(String),
    #[error("下载错误: {0}")]
    Download(String),
    #[error("生成已取消")]
    Cancelled,
    /// P3.2 B1：同一会话已有活动 Agent turn，门闩占用时返回。
    /// 携带当前活动 turn id，前端据此提示"任务执行中"，而非当作普通错误。
    #[error("任务正在执行中（turn {turn_id}），请等待完成或先取消")]
    TaskBusy { turn_id: String },
    /// 下载暂停信号。fetch 层通常就地消化暂停，此处保留作为跨层传播的防御变体。
    #[allow(dead_code)]
    #[error("下载已暂停")]
    Paused,
}

impl AppError {
    pub fn kind(&self) -> &'static str {
        match self {
            AppError::Io(_) => "io",
            AppError::Db(_) => "db",
            AppError::Http(_) => "http",
            AppError::Engine(_) => "engine",
            AppError::Config(_) => "config",
            AppError::Secret(_) => "secret",
            AppError::PermissionDenied(_) => "permission_denied",
            AppError::Download(_) => "download",
            AppError::Cancelled => "cancelled",
            AppError::TaskBusy { .. } => "task_busy",
            AppError::Paused => "paused",
        }
    }

    pub fn message(&self) -> String {
        self.to_string()
    }

    /// 结构化错误码，供前端精确分支处理（P3.1-D）。
    ///
    /// - `Secret(code)`：原样透传 secrets 层的语义码
    ///   （not_found / permission_denied / backend_unavailable / corrupted /
    ///   invalid_reference / storage_error），以及 keygen 的错误码
    ///   （missing_credential / prior_configuration_exists / …）。
    /// - `PermissionDenied`：应用原生对话框拒绝，单独用 `consent_denied`，
    ///   与系统钥匙串的 `permission_denied` 区分。
    /// - 其它变体：回落到 kind，避免前端拿到空值。
    ///
    /// 前端应优先读此字段，而不是解析 `message` 字符串。
    pub fn code(&self) -> &str {
        match self {
            AppError::Secret(code) => code,
            AppError::PermissionDenied(_) => "consent_denied",
            AppError::TaskBusy { .. } => "task_busy",
            other => other.kind(),
        }
    }
}

impl Serialize for AppError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut s = serializer.serialize_struct("AppError", 3)?;
        s.serialize_field("kind", self.kind())?;
        s.serialize_field("code", self.code())?;
        s.serialize_field("message", &self.message())?;
        s.end()
    }
}

impl From<std::io::Error> for AppError {
    fn from(e: std::io::Error) -> Self {
        AppError::Io(e.to_string())
    }
}

impl From<rusqlite::Error> for AppError {
    fn from(e: rusqlite::Error) -> Self {
        AppError::Db(e.to_string())
    }
}

impl From<serde_json::Error> for AppError {
    fn from(e: serde_json::Error) -> Self {
        AppError::Config(e.to_string())
    }
}

impl From<reqwest::Error> for AppError {
    fn from(e: reqwest::Error) -> Self {
        if e.is_timeout() {
            AppError::Http("请求超时，请检查网络或代理".into())
        } else if e.is_connect() {
            AppError::Http(format!("无法连接后端: {e}"))
        } else {
            AppError::Http(e.to_string())
        }
    }
}

impl From<tauri::Error> for AppError {
    fn from(e: tauri::Error) -> Self {
        AppError::Config(e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// P3.1-D：结构化 code 必须原样透传 secrets 语义码，
    /// 应用层授权拒绝用独立 code 与系统钥匙串拒绝区分。
    #[test]
    fn structured_code_is_exposed_for_frontend() {
        assert_eq!(AppError::Secret("permission_denied".into()).code(), "permission_denied");
        assert_eq!(AppError::Secret("missing_credential".into()).code(), "missing_credential");
        assert_eq!(AppError::Secret("backend_unavailable".into()).code(), "backend_unavailable");
        assert_eq!(
            AppError::PermissionDenied("x".into()).code(),
            "consent_denied",
            "应用原生对话框拒绝须与系统钥匙串 permission_denied 区分"
        );
        assert_eq!(AppError::Config("x".into()).code(), "config");
    }

    /// 序列化必须包含 code 字段，前端才能可靠读取而非解析 message。
    #[test]
    fn serialized_error_contains_code_field() {
        let json = serde_json::to_value(AppError::Secret("permission_denied".into())).unwrap();
        assert_eq!(json.get("kind").and_then(|v| v.as_str()), Some("secret"));
        assert_eq!(json.get("code").and_then(|v| v.as_str()), Some("permission_denied"));
        assert!(json.get("message").and_then(|v| v.as_str()).unwrap().contains("permission_denied"));
    }
}
