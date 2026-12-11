//! 能力探测协议（§9）：实测优先，声明兜底，结果缓存到 session。
//!
//! 探测策略：
//! - tools：发送带一个 dummy tool 的极小 prompt，观察返回是否含合法 tool_calls。
//! - vision：发送一张 8×8 的纯色 PNG，观察后端能否正常处理并返回描述；
//!   若出现明确的“无法看图”拒绝，则判定不支持。
//! - abort：统一走“断开 HTTP 连接 + 取消标志”降级路径，所有后端均支持，直接判定为 true。
//!
//! 关键边界：**只覆盖实测字段**（tools / vision / abort），其余能力沿用
//! `adapter.capabilities()` 的声明。旧实现用 `..Default::default()` 组装结果，
//! 会把适配器乐观声明的 reasoning / streaming / audio / toolsExec 全部抹成
//! 默认值——用户点一次“重新探测”，外部思考模型的 reasoning 就莫名变灰。
//! 另外，探测超时/网络错误返回 `None`（保留声明），只有后端明确给出否定结果
//! 才写 false，避免慢模型首次推理超时被误判成“不支持”。

use std::time::Duration;

use serde_json::json;

use crate::engine::adapter::{CancelToken, Capabilities, ChatMessage, ChatReq, EngineAdapter, ImageData};

/// 8×8 纯红 PNG。旧的 2×2 手工图 IDAT 不完整，mlx-vlm 会直接报
/// "broken data stream when reading image file"，把真视觉模型误判成不支持。
const TEST_PNG_B64: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAgAAAAICAIAAABLbSncAAAAEUlEQVR4nGO4o6GBFTEMLQkAe3tLAfuiUfAAAAAASUVORK5CYII=";

/// 探测超时（秒）。
const PROBE_TIMEOUT_SECS: u64 = 25;

/// 完整探测（tools + vision 并行）。两个探测各自超时，总耗时取较长者，
/// 不再是 25s + 25s 串行。未参与探测的能力一律保留适配器声明。
pub async fn probe(adapter: &dyn EngineAdapter) -> Capabilities {
    let declared = adapter.capabilities();
    let (tools, vision) = tokio::join!(
        tokio::time::timeout(Duration::from_secs(PROBE_TIMEOUT_SECS), probe_tools(adapter)),
        tokio::time::timeout(Duration::from_secs(PROBE_TIMEOUT_SECS), probe_vision(adapter)),
    );
    let mut caps = declared;
    // .ok().flatten()：外层 Result 处理超时，内层 Option 区分请求失败与明确否定。
    // 两者都只在拿到实测结论时才覆盖声明值。
    if let Some(tools) = tools.ok().flatten() {
        caps.tools = tools;
    }
    if let Some(vision) = vision.ok().flatten() {
        caps.vision = vision;
    }
    caps.abort = true;
    // 记录「模型支持工具调用」的探测结论：用户之后在界面上关掉工具时，
    // caps.tools 会变成 false，但 model_tools 仍应保留为 true，UI 才能区分
    // 「模型不支持」与「用户关闭了」。
    caps.model_tools = caps.tools;
    caps
}

/// 只探测 tools：模型切换后的常规路径，省掉每次切换固定等待的 25s 视觉探测。
/// vision 保留适配器声明（外部 provider 为乐观 true），由用户手动「重新探测」
/// 的完整探测或运行时拒绝错误确认；本地模型另有确定性判定，不走这里。
pub async fn probe_tools_only(adapter: &dyn EngineAdapter) -> Capabilities {
    let declared = adapter.capabilities();
    let tools = tokio::time::timeout(Duration::from_secs(PROBE_TIMEOUT_SECS), probe_tools(adapter))
        .await
        .ok()
        .flatten();
    let mut caps = declared;
    if let Some(tools) = tools {
        caps.tools = tools;
    }
    caps.abort = true;
    caps.model_tools = caps.tools;
    caps
}

/// `None` = 超时或请求失败，没有实测结论；`Some(v)` = 后端明确给出结论。
async fn probe_tools(adapter: &dyn EngineAdapter) -> Option<bool> {
    let tools = json!([{
        "type": "function",
        "function": {
            "name": "get_time",
            "description": "Return the current server time.",
            "parameters": { "type": "object", "properties": {}, "required": [] }
        }
    }]);
    let req = ChatReq {
        model: String::new(),
        messages: &[ChatMessage::text(
            "user",
            "Call the get_time tool now. Do not answer with plain text.",
        )],
        temperature: Some(0.0),
        top_p: Some(1.0),
        max_tokens: Some(128),
        reasoning_effort: Some("off".to_string()),
        tools: Some(&tools),
        ..Default::default()
    };
    let mut sink = |_delta| Ok(());
    match adapter
        .chat_stream(&req, &mut sink, &CancelToken::new())
        .await
    {
        // 空数组不代表支持工具：部分后端在不支持时也会返回 "tool_calls": []，
        // 与 /v1/chat/completions 的非流式口径保持一致。
        Ok(done) => Some(
            done.tool_calls
                .as_ref()
                .and_then(|v| v.as_array())
                .is_some_and(|items| !items.is_empty()),
        ),
        Err(_) => None,
    }
}

async fn probe_vision(adapter: &dyn EngineAdapter) -> Option<bool> {
    let mut message = ChatMessage::text(
        "user",
        "Describe the colors in this image in a few words.",
    );
    message.images = Some(vec![ImageData::png(TEST_PNG_B64)]);
    let req = ChatReq {
        model: String::new(),
        messages: &[message],
        temperature: Some(0.0),
        top_p: Some(1.0),
        max_tokens: Some(48),
        reasoning_effort: Some("off".to_string()),
        tools: None,
        ..Default::default()
    };
    let mut sink = |_delta| Ok(());
    match adapter
        .chat_stream(&req, &mut sink, &CancelToken::new())
        .await
    {
        Ok(done) => {
            let text = done.content.trim();
            if text.is_empty() {
                return Some(false);
            }
            // 只匹配「明确拒绝图片」的完整短语。旧的宽泛词（如单独的「不能」）
            // 会把「我不能确定具体色号」这类正常视觉回答误判成不支持。
            Some(!vision_refused(text))
        }
        Err(_) => None,
    }
}

/// 判断回答是否明确拒绝了图片输入。短语必须带 image/图片语境，
/// 避免把视觉模型正常的「我不能确定」「无法判断色号」误判成不支持。
fn vision_refused(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    const REFUSALS: [&str; 12] = [
        "cannot see",
        "can't see",
        "unable to see",
        "no image",
        "don't support image",
        "does not support image",
        "image input is not supported",
        "images are not supported",
        "image_url is not supported",
        "不支持图片",
        "无法看到图片",
        "不能处理图片",
    ];
    REFUSALS.iter().any(|needle| lower.contains(needle))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::adapter::{ChatDone, DeltaSink};
    use crate::error::{AppError, AppResult};
    use crate::types::ModelRecord;
    use async_trait::async_trait;

    /// 可控适配器：tools 返回/不返回 tool_calls，vision 返回描述/拒绝，
    /// fail=true 模拟请求失败（与“明确否定”必须区分开）。
    struct StubAdapter {
        declared: Capabilities,
        tools_calls: bool,
        vision_answer: &'static str,
        fail: bool,
    }

    #[async_trait]
    impl EngineAdapter for StubAdapter {
        fn label(&self) -> &str {
            "stub"
        }
        fn backend(&self) -> &'static str {
            "stub"
        }
        async fn list_models(&self) -> AppResult<Vec<ModelRecord>> {
            Ok(vec![])
        }
        async fn chat_stream(
            &self,
            req: &ChatReq<'_>,
            _sink: DeltaSink<'_>,
            _cancel: &CancelToken,
        ) -> AppResult<ChatDone> {
            if self.fail {
                return Err(AppError::Engine("stub failure".into()));
            }
            let is_vision = req
                .messages
                .first()
                .and_then(|m| m.images.as_ref())
                .is_some();
            if is_vision {
                Ok(ChatDone {
                    content: self.vision_answer.to_string(),
                    ..Default::default()
                })
            } else {
                let tool_calls = self
                    .tools_calls
                    .then(|| json!([{ "id": "1", "type": "function" }]));
                Ok(ChatDone {
                    content: "ok".into(),
                    tool_calls,
                    ..Default::default()
                })
            }
        }
        async fn chat_once(&self, req: &ChatReq<'_>, _cancel: &CancelToken) -> AppResult<ChatDone> {
            if self.fail {
                return Err(AppError::Engine("stub failure".into()));
            }
            Ok(ChatDone {
                content: req.messages.first().map(|m| m.content.clone()).unwrap_or_default(),
                ..Default::default()
            })
        }
        async fn abort(&self) -> AppResult<()> {
            Ok(())
        }
        fn capabilities(&self) -> Capabilities {
            self.declared
        }
    }

    fn declared_all() -> Capabilities {
        Capabilities {
            tools: true,
            vision: true,
            abort: false,
            streaming: true,
            reasoning: true,
            audio: true,
            tools_exec: true,
            model_tools: true,
        }
    }

    #[tokio::test]
    async fn full_probe_overrides_only_measured_fields() {
        let adapter = StubAdapter {
            declared: declared_all(),
            tools_calls: false,
            vision_answer: "不支持图片输入",
            fail: false,
        };
        let caps = probe(&adapter).await;
        assert!(!caps.tools, "实测未调用工具应覆盖声明");
        assert!(!caps.vision, "实测明确拒绝图片应覆盖声明");
        assert!(caps.abort, "abort 是所有后端都支持的降级路径");
        assert!(caps.streaming && caps.reasoning && caps.audio && caps.tools_exec,
            "未参与探测的能力必须保留适配器声明，不能被 Default 抹掉");
    }

    #[tokio::test]
    async fn tools_only_probe_preserves_vision_reasoning_and_other_declarations() {
        let declared = Capabilities {
            tools: false,
            vision: true,
            reasoning: true,
            audio: true,
            tools_exec: false,
            ..Default::default()
        };
        let adapter = StubAdapter {
            declared,
            tools_calls: true,
            vision_answer: "red",
            fail: false,
        };
        let caps = probe_tools_only(&adapter).await;
        assert!(caps.tools, "实测工具调用应覆盖声明");
        assert!(caps.vision, "只探测 tools 时不得把视觉声明改成 false");
        assert!(caps.reasoning, "只探测 tools 时不得抹掉思考声明");
        assert!(caps.audio);
        assert!(!caps.tools_exec, "未参与探测的 false 声明也不应被 Default 翻成 true");
    }

    #[tokio::test]
    async fn probe_failure_keeps_declared_capabilities() {
        let adapter = StubAdapter {
            declared: declared_all(),
            tools_calls: false,
            vision_answer: "red",
            fail: true,
        };
        let caps = probe(&adapter).await;
        assert!(caps.tools && caps.vision && caps.reasoning,
            "请求失败/超时不是否定结论，必须保留声明，避免慢模型被误判");
        assert!(caps.abort);
    }

    #[test]
    fn refusal_filter_is_case_insensitive() {
        assert!(vision_refused("I CANNOT SEE the image"));
        assert!(vision_refused("Images are not supported by this model"));
        assert!(vision_refused("不支持图片输入"));
    }

    #[test]
    fn normal_hedging_does_not_count_as_refusal() {
        assert!(!vision_refused("我不能确定具体色号，但整体偏红"));
        assert!(!vision_refused("无法判断准确色值，看起来是红色和蓝色"));
        assert!(!vision_refused("红色"));
    }
}
