//! 模型输出协议层：把「思考 / 正文 / 工具调用」从各家运行时格式里统一拆出来。
//!
//! 为什么单独一层：思考标签、控制标记、重复循环在不同运行时表现各不相同。
//! 分散在各适配器里处理时，会出现「这个模型正常、那个模型把推理当回答」的
//! 不一致（典型症状：正文里冒出 `</think>` 和整段英文推理）。这里集中做两件事：
//! 1. 分流：思考与正文永远分开，标签本身绝不出现在正文里；
//! 2. 体检：识别控制标记残留、明显重复、只有思考没有正文，供界面提示用户。

use serde::Serialize;

use crate::engine::adapter::ChatDone;

/// 思考标签对，含全角写法（部分中文模型会输出全角尖括号）。
const THINK_PAIRS: &[(&str, &str)] = &[
    ("<thinking>", "</thinking>"),
    ("<think>", "</think>"),
    ("＜thinking＞", "＜/thinking＞"),
    ("＜think＞", "＜/think＞"),
];

/// 模板/后端可能泄漏到正文里的控制标记。
const CONTROL_MARKERS: &[&str] = &[
    "<|im_start|>",
    "<|im_end|>",
    "<|endoftext|>",
    "<|eot_id|>",
    "<|end_of_text|>",
    "<｜end▁of▁thinking｜>",
    "<｜begin▁of▁sentence｜>",
];

/// Qwen3-Next / Qwen4 等模型在 reasoning 模式下使用的「思考结束」标记：
/// 与 `<think>` 开场配合，标记之前是思考、之后是正文。本机 Qwen4 词表用的是
/// `<think>/</think>`，但同类变体（用户实测）会输出该标记。它既是思考分隔符，
/// 也可能作为孤立控制标记泄漏，因此在分流与清理两处都要正确处理。
const THINK_END_MARKER: &str = "<｜end▁of▁thinking｜>";

/// 全部思考标签（开场 + 闭合 + 思考结束标记），常量数组。
///
/// tag_prefix_suffix_len 在**每个 delta** 上都会调用一次；此前它每次都新建
/// 一个 Vec 再收集标签——纯浪费的堆分配，出现在解码热路径上。
const ALL_TAGS: [&str; 9] = [
    "<thinking>",
    "</thinking>",
    "<think>",
    "</think>",
    "＜thinking＞",
    "＜/thinking＞",
    "＜think＞",
    "＜/think＞",
    THINK_END_MARKER,
];

/// 尾部有多少字节仍可能是某个标签的开头：只保留这部分继续等下一块，
/// 其余文字立即交出去，避免正常回答被无谓缓冲到流结束。
fn tag_prefix_suffix_len(text: &str) -> usize {
    let max_tag = ALL_TAGS.iter().map(|tag| tag.len()).max().unwrap_or(0);
    let mut pos = text.len().saturating_sub(max_tag.saturating_sub(1));
    while pos < text.len() && !text.is_char_boundary(pos) {
        pos += 1;
    }
    let mut keep = 0;
    while pos < text.len() {
        let suffix = &text[pos..];
        if ALL_TAGS.iter().any(|tag| tag.starts_with(suffix)) {
            keep = text.len() - pos;
        }
        pos += 1;
        while pos < text.len() && !text.is_char_boundary(pos) {
            pos += 1;
        }
    }
    keep
}

fn find_open(text: &str) -> Option<(usize, usize, &'static str)> {
    let mut best: Option<(usize, usize, &'static str)> = None;
    for (open, close) in THINK_PAIRS {
        if let Some(pos) = text.find(open) {
            let better = best.map_or(true, |(p, len, _)| pos < p || (pos == p && open.len() > len));
            if better {
                best = Some((pos, open.len(), close));
            }
        }
    }
    best
}

/// 文本里最早出现的闭合标签位置与长度（不看开场标签）。
///
/// 不少运行时把 ` thinking` 放进 chat template，模型只负责输出闭合标签；
/// 这种「孤儿闭合标签」必须当成思考结束，否则整段推理会被当成回答正文。
fn find_orphan_close(text: &str) -> Option<(usize, usize)> {
    let mut best: Option<(usize, usize)> = None;
    for (_, close) in THINK_PAIRS {
        if let Some(pos) = text.find(close) {
            let better = best.map_or(true, |(p, _)| pos < p);
            if better {
                best = Some((pos, close.len()));
            }
        }
    }
    // Qwen3-Next/4 的思考结束标记同样表示「前面是思考」：即便没有 <think> 开场，
    // 也要把标记前的内容分流到 thinking，而不是留在正文里。
    if let Some(pos) = text.find(THINK_END_MARKER) {
        let better = best.map_or(true, |(p, _)| pos < p);
        if better {
            best = Some((pos, THINK_END_MARKER.len()));
        }
    }
    best
}

/// 流式分流状态机：SSE/Ollama 的增量可能在任意字节切开标签，
/// 用尾部缓冲拼接后再判定。
#[derive(Default)]
pub struct Reasoner {
    pending: String,
    close: Option<&'static str>,
}

impl Reasoner {
    /// 输入一段新文本，返回（思考片段, 正文片段）。
    pub fn push(&mut self, chunk: &str) -> (String, String) {
        if chunk.is_empty() {
            return (String::new(), String::new());
        }
        self.pending.push_str(chunk);
        let mut thinking = String::new();
        let mut content = String::new();
        loop {
            if let Some(close) = self.close {
                // 成对闭合标签与 Qwen 思考结束标记谁先出现谁就结束思考：
                // 有的模型用 <think>…</think>，有的用 <think>…<｜end▁of▁thinking｜>，
                // 只等前者会让后者整段正文被吞进思考。
                let paired = self.pending.find(close).map(|p| (p, close.len()));
                let qwen = self.pending
                    .find(THINK_END_MARKER)
                    .map(|p| (p, THINK_END_MARKER.len()));
                let hit = match (paired, qwen) {
                    (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                };
                if let Some((pos, len)) = hit {
                    thinking.push_str(&self.pending[..pos]);
                    self.pending.drain(..pos + len);
                    self.close = None;
                    continue;
                }
            } else {
                match (find_open(&self.pending), find_orphan_close(&self.pending)) {
                    (Some((pos, len, close)), tail) if tail.map_or(true, |(p, _)| pos <= p) => {
                        content.push_str(&self.pending[..pos]);
                        self.pending.drain(..pos + len);
                        self.close = Some(close);
                        continue;
                    }
                    (_, Some((pos, len))) => {
                        // 只有闭合标签：标签前是模型没带开场标签的推理，
                        // 归到思考里；标签本身从正文彻底丢掉。
                        thinking.push_str(&self.pending[..pos]);
                        self.pending.drain(..pos + len);
                        continue;
                    }
                    _ => {}
                }
            }
            break;
        }
        let cut = self.pending.len() - tag_prefix_suffix_len(&self.pending);
        if cut > 0 {
            // split_off 一次 memcpy 换出前缀；drain(..).collect() 是逐字符拷贝
            // （String 的 Extend<char> 每次 push 一个字符并做边界检查），
            // 这段在每个 delta 上都要走一遍。
            let flush: String = {
                let tail = self.pending.split_off(cut);
                std::mem::replace(&mut self.pending, tail)
            };
            if self.close.is_some() {
                thinking.push_str(&flush);
            } else {
                content.push_str(&flush);
            }
        }
        (thinking, content)
    }

    /// 流结束时吐出残留尾部（未闭合标签的尾部归思考）。
    pub fn finish(&mut self) -> (String, String) {
        let rest = std::mem::take(&mut self.pending);
        if self.close.take().is_some() {
            (rest, String::new())
        } else {
            (String::new(), rest)
        }
    }
}

/// 非流式：把正文里内嵌的思考标签拆出来。返回（正文, 思考）。
pub fn split_reasoning(text: &str) -> (String, Option<String>) {
    let mut reasoner = Reasoner::default();
    let (mut thinking, mut content) = reasoner.push(text);
    let (tail_thinking, tail_content) = reasoner.finish();
    thinking.push_str(&tail_thinking);
    content.push_str(&tail_content);
    let thinking = thinking.trim();
    if thinking.is_empty() {
        (content, None)
    } else {
        (content, Some(thinking.to_string()))
    }
}

/// 清理正文里的控制标记，返回（清理后正文, 是否发生过清理）。
pub fn strip_control_markers(text: &str) -> (String, bool) {
    let mut out = text.to_string();
    let mut touched = false;
    for marker in CONTROL_MARKERS {
        if out.contains(marker) {
            out = out.replace(marker, "");
            touched = true;
        }
    }
    if !touched {
        return (out, false);
    }
    // 标记常独占一行，清理后留下空行：最多保留一个空行，避免消息里出现大段空白。
    let mut cleaned = String::with_capacity(out.len());
    let mut blank = 0;
    for line in out.split('\n') {
        if line.trim().is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        if !cleaned.is_empty() {
            cleaned.push('\n');
        }
        cleaned.push_str(line);
    }
    (cleaned.trim().to_string(), true)
}

/// 输出异常：给用户一句能看懂的说明，而不是让他自己猜为什么答案怪。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputAnomaly {
    /// control_marker / loop / thinking_only / empty
    pub kind: String,
    pub detail: String,
}

/// 同一段文本连续重复到这种程度，才判为「循环」。
const LOOP_MIN_REPEAT: usize = 4;

/// 判定循环时尝试的重复单元长度（字符）。模型陷入循环时单元长度并不固定，
/// 这里扫一小组常见值，只要有一种长度连续重复足够多次就判为循环。
const LOOP_UNITS: &[usize] = &[8, 12, 16, 24, 32, 48, 64, 96];
/// 只体检前 4000 字符：长回答里的局部重复很常见，不该报错。
const LOOP_SCAN_LIMIT: usize = 4000;

/// 找正文里明显的小片段死循环：同一片段连续重复 ≥4 次。
fn looks_like_loop(text: &str) -> bool {
    let chars: Vec<char> = text.chars().take(LOOP_SCAN_LIMIT).collect();
    for unit in LOOP_UNITS {
        if unit * LOOP_MIN_REPEAT > chars.len() {
            continue;
        }
        let mut index = 0;
        while index + unit * LOOP_MIN_REPEAT <= chars.len() {
            let window = &chars[index..index + unit];
            let mut next = index + unit;
            let mut repeat = 1;
            while next + unit <= chars.len() && &chars[next..next + unit] == window {
                repeat += 1;
                next += unit;
            }
            if repeat >= LOOP_MIN_REPEAT {
                return true;
            }
            index += 1;
        }
    }
    false
}

/// 体检一轮输出：返回需要提示用户的异常（空列表 = 正常）。
pub fn inspect(done: &ChatDone) -> Vec<OutputAnomaly> {
    let mut anomalies = Vec::new();
    let content = done.content.trim();
    let thinking = done.thinking.as_deref().unwrap_or("").trim();

    if content.is_empty() && thinking.is_empty() && done.tool_calls.is_none() {
        anomalies.push(OutputAnomaly {
            kind: "empty".into(),
            detail: "模型没有返回任何内容，可能是上下文超限或服务提前中断。".into(),
        });
        return anomalies;
    }
    if content.is_empty() && !thinking.is_empty() && done.tool_calls.is_none() {
        anomalies.push(OutputAnomaly {
            kind: "thinking_only".into(),
            detail: "这一轮只有推理没有正文，输出可能被长度上限截断。".into(),
        });
    }
    if CONTROL_MARKERS.iter().any(|marker| done.content.contains(marker)) {
        anomalies.push(OutputAnomaly {
            kind: "control_marker".into(),
            detail: "输出里带有模板控制标记，已自动清理。".into(),
        });
    }
    if looks_like_loop(content) {
        anomalies.push(OutputAnomaly {
            kind: "loop".into(),
            detail: "输出出现重复循环，建议缩短问题或降低温度后重试。".into(),
        });
    }
    anomalies
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_paired_think_tags() {
        let (content, thinking) = split_reasoning("<think> 需要友好回答 </think>\n你好！");
        assert_eq!(content.trim(), "你好！");
        assert_eq!(thinking.as_deref(), Some("需要友好回答"));
    }

    #[test]
    fn splits_orphan_close_tag_into_thinking() {
        let (content, thinking) = split_reasoning("先想一下…\n</think>最终答案");
        assert_eq!(content, "最终答案");
        assert_eq!(thinking.as_deref(), Some("先想一下…"));
    }

    #[test]
    fn supports_full_width_tags() {
        let (content, thinking) = split_reasoning("＜think＞推理＜/think＞答案");
        assert_eq!(content, "答案");
        assert_eq!(thinking.as_deref(), Some("推理"));
    }

    #[test]
    fn keeps_plain_answer_untouched() {
        let (content, thinking) = split_reasoning("普通回答");
        assert_eq!(content, "普通回答");
        assert!(thinking.is_none());
    }

    #[test]
    fn strips_control_markers_and_blank_lines() {
        let (text, touched) = strip_control_markers("第一行\n\n<|im_end|>\n\n\n第二行");
        assert!(touched);
        assert!(!text.contains("<|im_end|>"));
        assert!(text.contains("第一行"));
        assert!(text.contains("第二行"));
        assert!(!text.contains("\n\n\n"));
    }

    #[test]
    fn detects_repeated_loop() {
        let looped = "abcdefghijklmnop".repeat(10);
        assert!(looks_like_loop(&looped));
        assert!(!looks_like_loop("这是一段正常的、长度足够但完全不重复的模型回答内容。"));
    }

    #[test]
    fn splits_qwen_end_thinking_marker_as_separator() {
        // P3.5 修复回归：Qwen3-Next/4 用 <｜end▁of▁thinking｜> 表示思考结束。
        // 不能只把它当控制标记删掉——否则「思考+答案」会被拼成一段正文。
        let (content, thinking) = split_reasoning("这是思考过程<｜end▁of▁thinking｜>这是最终答案");
        assert_eq!(content, "这是最终答案");
        assert_eq!(thinking.as_deref(), Some("这是思考过程"));
    }

    #[test]
    fn splits_qwen_marker_after_think_open() {
        // <think> 开场 + Qwen 结束标记（而非 </think>）：正文不能被吞进思考。
        let (content, thinking) = split_reasoning("<think>思考中<｜end▁of▁thinking｜>最终回答");
        assert_eq!(content, "最终回答");
        assert_eq!(thinking.as_deref(), Some("思考中"));
    }

    #[test]
    fn qwen_marker_stream_across_chunks() {
        // 流式跨块：Qwen 真实输出先有 <think> 开场，结束标记被 SSE 切开时
        // 仍要正确分离（依赖 close 分支识别 THINK_END_MARKER + ALL_TAGS 尾部缓冲）。
        let mut r = Reasoner::default();
        let a = r.push("<think>思考<｜end▁of▁thin");
        let b = r.push("king｜>答案");
        let mut thinking = a.0 + &b.0;
        let mut content = a.1 + &b.1;
        let (tt, tc) = r.finish();
        thinking.push_str(&tt);
        content.push_str(&tc);
        assert_eq!(content.trim(), "答案");
        assert_eq!(thinking.trim(), "思考");
    }

    #[test]
    fn reports_thinking_only_and_control_marker() {
        let done = ChatDone {
            content: "答案<|im_end|>".into(),
            thinking: Some("推理".into()),
            tool_calls: None,
            ..Default::default()
        };
        let found = inspect(&done);
        assert!(found.iter().any(|item| item.kind == "control_marker"));
        assert!(!found.iter().any(|item| item.kind == "thinking_only"));

        let only_thinking = ChatDone {
            content: "  ".into(),
            thinking: Some("推理".into()),
            ..Default::default()
        };
        assert!(inspect(&only_thinking)
            .iter()
            .any(|item| item.kind == "thinking_only"));
    }
}
