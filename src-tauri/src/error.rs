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
            AppError::Paused => "paused",
        }
    }

    pub fn message(&self) -> String {
        self.to_string()
    }
}

impl Serialize for AppError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut s = serializer.serialize_struct("AppError", 2)?;
        s.serialize_field("kind", self.kind())?;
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
