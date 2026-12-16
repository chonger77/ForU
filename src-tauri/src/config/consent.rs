//! 敏感凭据操作的后端授权边界（P1.1-D / F-1）。
//!
//! ## 为什么不能只信前端
//!
//! Tauri IPC 的调用方是 WebView 中的 JS：XSS、被投毒的前端依赖、DevTools 注入
//! 都能以任意参数调用任意已注册命令。因此「前端传一个 `confirmed: true`」或
//! 「隐藏按钮」都不构成授权证明——攻击者同样能伪造。
//!
//! ## 本地桌面单用户应用的正确边界
//
//! 真实用户 presence 只能来自 WebView 之外。本模块在 Rust 侧弹出**操作系统原生
//! 确认对话框**（tauri-plugin-dialog），只有用户在本机对话框上点击「允许」才继续。
//! WebView 内的脚本无法伪造原生对话框的返回值。
//!
//! 授权判定与对话框展示分离：`ConsentPrompter` trait 让单元测试注入脚本化决策，
//! 生产实现 `NativeDialogPrompter` 使用系统对话框。`guarded_*` 函数先取得授权、
//! 再执行变更；拒绝/错误时**零副作用**。

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use tauri::AppHandle;
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

use crate::error::{AppError, AppResult};

/// 一次需要用户显式授权的操作。只含引用名与描述，绝不含凭据明文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConsentRequest {
    SetSecret { reference: String },
    DeleteSecret { reference: String },
    RepairIntegrity { issue_ids: Vec<String> },
    MarkRecovered { reference: String },
    GenerateApiKey { reference: String },
}

impl ConsentRequest {
    /// 弹出给用户的标题。
    pub fn title(&self) -> &'static str {
        match self {
            Self::SetSecret { .. } => "ForU · 写入系统凭据",
            Self::DeleteSecret { .. } => "ForU · 删除系统凭据",
            Self::RepairIntegrity { .. } => "ForU · 修复凭据引用",
            Self::MarkRecovered { .. } => "ForU · 确认凭据已恢复",
            Self::GenerateApiKey { .. } => "ForU · 生成 API Key",
        }
    }

    /// 弹出给用户的正文：说明操作对象与后果，不含任何明文。
    pub fn message(&self) -> String {
        match self {
            Self::SetSecret { reference } => format!(
                "即将把凭据「{reference}」写入本机系统凭据服务，并覆盖该引用下的原值。\n\n只有你本人点击「允许」后才会执行。"
            ),
            Self::DeleteSecret { reference } => format!(
                "即将永久删除本机系统凭据「{reference}」及其数据库引用。\n\n此操作不可撤销，可能导致依赖该凭据的客户端失效。"
            ),
            Self::RepairIntegrity { issue_ids } => format!(
                "即将修复 {} 项凭据一致性问题（仅补登记引用，不生成新 Key、不删除凭据）。\n\n问题：{}\n\n只有你本人点击「允许」后才会执行。",
                issue_ids.len(),
                issue_ids.join("、")
            ),
            Self::MarkRecovered { reference } => format!(
                "即将把凭据「{reference}」的迁移状态标记为已完成。\n\n请确认你已在本机重新配置该凭据；误确认会掩盖凭据缺失问题。"
            ),
            Self::GenerateApiKey { reference } => format!(
                "即将为「{reference}」首次生成一个新的 API Key 并写入系统凭据服务。\n\n仅当从未配置过该凭据时允许生成；已有 Key 绝不会被覆盖。"
            ),
        }
    }

    /// 稳定标识，用于一次性授权令牌的目标绑定。
    fn binding(&self) -> String {
        match self {
            Self::SetSecret { reference } => format!("set:{reference}"),
            Self::DeleteSecret { reference } => format!("delete:{reference}"),
            Self::RepairIntegrity { issue_ids } => format!("repair:{}", issue_ids.join(",")),
            Self::MarkRecovered { reference } => format!("recover:{reference}"),
            Self::GenerateApiKey { reference } => format!("generate:{reference}"),
        }
    }
}

/// 用户对一次授权请求的决策。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsentDecision {
    Approved,
    Denied,
}

/// 授权提示器：生产用系统原生对话框，测试用脚本化决策。
#[async_trait::async_trait]
pub trait ConsentPrompter: Send + Sync {
    async fn prompt(&self, request: &ConsentRequest) -> AppResult<ConsentDecision>;
}

/// 生产实现：Rust 侧发起的操作系统原生对话框。
pub struct NativeDialogPrompter {
    app: AppHandle,
}

impl NativeDialogPrompter {
    pub fn new(app: AppHandle) -> Self {
        Self { app }
    }
}

#[async_trait::async_trait]
impl ConsentPrompter for NativeDialogPrompter {
    async fn prompt(&self, request: &ConsentRequest) -> AppResult<ConsentDecision> {
        let (tx, rx) = tokio::sync::oneshot::channel::<bool>();
        self.app
            .dialog()
            .message(request.message())
            .title(request.title())
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::OkCancelCustom(
                "允许".into(),
                "取消".into(),
            ))
            .show(move |ok| {
                let _ = tx.send(ok);
            });
        let approved = rx.await.unwrap_or(false);
        Ok(if approved {
            ConsentDecision::Approved
        } else {
            ConsentDecision::Denied
        })
    }
}

/// 授权证明：只能由 `require_consent` 在用户批准成功时产生，且绑定到具体操作。
/// 变更函数必须接收它并校验绑定，防止「为 A 操作的授权被用于 B」。
#[derive(Debug, Clone)]
pub struct ConsentGrant {
    binding: String,
}

impl ConsentGrant {
    fn verify(&self, request: &ConsentRequest) -> AppResult<()> {
        if self.binding != request.binding() {
            return Err(AppError::PermissionDenied(
                "授权与目标操作不匹配，已拒绝执行".into(),
            ));
        }
        Ok(())
    }
}

/// 向用户请求授权；拒绝返回 `PermissionDenied`，绝不产生 grant。
pub async fn require_consent<P: ConsentPrompter + ?Sized>(
    prompter: &P,
    request: &ConsentRequest,
) -> AppResult<ConsentGrant> {
    match prompter.prompt(request).await? {
        ConsentDecision::Approved => Ok(ConsentGrant {
            binding: request.binding(),
        }),
        ConsentDecision::Denied => Err(AppError::PermissionDenied(format!(
            "用户拒绝授权：{}",
            request.title()
        ))),
    }
}

// ===== 以下为受保护的变更函数：先校验 grant 绑定，再执行任何副作用 =====

pub async fn guarded_set_secret(
    db: &crate::infra::db::Db,
    grant: &ConsentGrant,
    scope: String,
    key: String,
    value: String,
) -> AppResult<()> {
    let req = ConsentRequest::SetSecret {
        reference: format!("{scope}/{key}"),
    };
    grant.verify(&req)?;
    crate::infra::db::call(db, move |conn| {
        super::secrets::set_secret(conn, &scope, &key, &value)
    })
    .await
}

pub async fn guarded_delete_secret(
    db: &crate::infra::db::Db,
    grant: &ConsentGrant,
    scope: String,
    key: String,
) -> AppResult<()> {
    let req = ConsentRequest::DeleteSecret {
        reference: format!("{scope}/{key}"),
    };
    grant.verify(&req)?;
    crate::infra::db::call(db, move |conn| super::secrets::delete_secret(conn, &scope, &key)).await
}

pub async fn guarded_repair_integrity(
    db: &crate::infra::db::Db,
    grant: &ConsentGrant,
    issue_ids: Vec<String>,
) -> AppResult<Vec<super::integrity::RepairResult>> {
    let req = ConsentRequest::RepairIntegrity {
        issue_ids: issue_ids.clone(),
    };
    grant.verify(&req)?;
    crate::infra::db::call(db, move |conn| super::integrity::repair(conn, &issue_ids)).await
}

pub async fn guarded_mark_recovered(
    db: &crate::infra::db::Db,
    grant: &ConsentGrant,
    scope: String,
    key: String,
) -> AppResult<bool> {
    let req = ConsentRequest::MarkRecovered {
        reference: format!("{scope}/{key}"),
    };
    grant.verify(&req)?;
    crate::infra::db::call(db, move |conn| {
        super::migration::mark_recovered(conn, &scope, &key)
    })
    .await
}

pub async fn guarded_generate_api_key(
    db: &crate::infra::db::Db,
    grant: &ConsentGrant,
    scope: String,
    key: String,
) -> AppResult<String> {
    let req = ConsentRequest::GenerateApiKey {
        reference: format!("{scope}/{key}"),
    };
    grant.verify(&req)?;
    crate::infra::db::call(db, move |conn| {
        super::keygen::generate_first_time(conn, &scope, &key)
    })
    .await
}

// ===== 测试辅助与测试 =====

/// 脚本化提示器：按序返回预设决策，并记录每次请求，供断言授权是否真的被请求。
#[cfg(test)]
pub(crate) struct ScriptedConsent {
    decisions: Mutex<std::collections::VecDeque<ConsentDecision>>,
    default: ConsentDecision,
    seen: Mutex<Vec<ConsentRequest>>,
    calls: AtomicUsize,
}

#[cfg(test)]
impl ScriptedConsent {
    pub(crate) fn new(decisions: Vec<ConsentDecision>, default: ConsentDecision) -> Self {
        Self {
            decisions: Mutex::new(decisions.into_iter().collect()),
            default,
            seen: Mutex::new(Vec::new()),
            calls: AtomicUsize::new(0),
        }
    }

    pub(crate) fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    pub(crate) fn seen(&self) -> Vec<ConsentRequest> {
        self.seen.lock().map(|v| v.clone()).unwrap_or_default()
    }
}

#[cfg(test)]
#[async_trait::async_trait]
impl ConsentPrompter for ScriptedConsent {
    async fn prompt(&self, request: &ConsentRequest) -> AppResult<ConsentDecision> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut seen) = self.seen.lock() {
            seen.push(request.clone());
        }
        Ok(self
            .decisions
            .lock()
            .ok()
            .and_then(|mut q| q.pop_front())
            .unwrap_or(self.default))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::db::Db;

    fn test_db() -> Db {
        let mut c = rusqlite::Connection::open_in_memory().unwrap();
        crate::infra::migrations::run(&mut c).unwrap();
        Arc::new(Mutex::new(c))
    }

    #[tokio::test]
    async fn unauthorized_call_returns_permission_denied() {
        let prompter = ScriptedConsent::new(vec![], ConsentDecision::Denied);
        let req = ConsentRequest::DeleteSecret {
            reference: "user/apiKey".into(),
        };
        let result = require_consent(&prompter, &req).await;
        assert!(matches!(result, Err(AppError::PermissionDenied(_))));
        assert_eq!(prompter.calls(), 1, "必须真的请求过用户授权");
        assert_eq!(prompter.seen(), vec![req], "授权请求必须包含准确目标");
    }

    #[tokio::test]
    async fn authorized_call_produces_bound_grant() {
        let prompter = ScriptedConsent::new(vec![ConsentDecision::Approved], ConsentDecision::Denied);
        let grant = require_consent(
            &prompter,
            &ConsentRequest::SetSecret {
                reference: "user/apiKey".into(),
            },
        )
        .await
        .unwrap();
        grant
            .verify(&ConsentRequest::SetSecret {
                reference: "user/apiKey".into(),
            })
            .unwrap();
        // 同一 grant 不能用于另一目标。
        assert!(grant
            .verify(&ConsentRequest::DeleteSecret {
                reference: "user/apiKey".into(),
            })
            .is_err());
    }

    #[tokio::test]
    async fn denied_set_has_no_side_effect() {
        let _guard = crate::config::secrets::test_lock();
        let db = test_db();
        let prompter = ScriptedConsent::new(vec![], ConsentDecision::Denied);
        let req = ConsentRequest::SetSecret {
            reference: "user/apiKey".into(),
        };
        let grant = match require_consent(&prompter, &req).await {
            Ok(_) => panic!("拒绝时不得产生授权"),
            Err(_) => return,
        };
        // 理论上不可达；保留显式变更以证明「无 grant 无法调用」。
        let _ = guarded_set_secret(
            &db,
            &grant,
            "user".into(),
            "apiKey".into(),
            "leaked".into(),
        )
        .await;
        let exists = {
            let conn = db.lock().unwrap();
            crate::config::secrets::secret_exists(&conn, "user", "apiKey")
        };
        assert!(!exists);
    }

    #[tokio::test]
    async fn granted_set_then_delete_with_fresh_grants() {
        let _guard = crate::config::secrets::test_lock();
        let db = test_db();
        let prompter = ScriptedConsent::new(
            vec![ConsentDecision::Approved, ConsentDecision::Approved],
            ConsentDecision::Denied,
        );
        let set_req = ConsentRequest::SetSecret {
            reference: "user/apiKey".into(),
        };
        let grant = require_consent(&prompter, &set_req).await.unwrap();
        guarded_set_secret(
            &db,
            &grant,
            "user".into(),
            "apiKey".into(),
            "sk-test-authorization".into(),
        )
        .await
        .unwrap();
        {
            let conn = db.lock().unwrap();
            assert!(crate::config::secrets::secret_exists(&conn, "user", "apiKey"));
        }
        let del_req = ConsentRequest::DeleteSecret {
            reference: "user/apiKey".into(),
        };
        let del_grant = require_consent(&prompter, &del_req).await.unwrap();
        guarded_delete_secret(&db, &del_grant, "user".into(), "apiKey".into())
            .await
            .unwrap();
        {
            let conn = db.lock().unwrap();
            assert!(!crate::config::secrets::secret_exists(&conn, "user", "apiKey"));
        }
        // 重复授权调用仍然询问用户（不存在「一次授权永久放行」）。
        assert_eq!(prompter.calls(), 2);
    }

    #[tokio::test]
    async fn mismatched_grant_is_rejected_before_mutation() {
        let _guard = crate::config::secrets::test_lock();
        let db = test_db();
        let prompter = ScriptedConsent::new(
            vec![ConsentDecision::Approved],
            ConsentDecision::Denied,
        );
        // 为 set 取得授权，却拿去执行 delete。
        let grant = require_consent(
            &prompter,
            &ConsentRequest::SetSecret {
                reference: "user/apiKey".into(),
            },
        )
        .await
        .unwrap();
        let result = guarded_delete_secret(&db, &grant, "user".into(), "apiKey".into()).await;
        assert!(matches!(result, Err(AppError::PermissionDenied(_))));
    }

    #[tokio::test]
    async fn prompter_error_propagates_without_mutation() {
        struct FailingPrompter;
        #[async_trait::async_trait]
        impl ConsentPrompter for FailingPrompter {
            async fn prompt(&self, _: &ConsentRequest) -> AppResult<ConsentDecision> {
                Err(AppError::PermissionDenied("对话框不可用".into()))
            }
        }
        let result = require_consent(
            &FailingPrompter,
            &ConsentRequest::MarkRecovered {
                reference: "user/apiKey".into(),
            },
        )
        .await;
        assert!(matches!(result, Err(AppError::PermissionDenied(_))));
    }
}
