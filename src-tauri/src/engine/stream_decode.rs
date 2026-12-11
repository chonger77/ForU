//! 流式响应增量 UTF-8 解码。
//!
//! reqwest 的 `bytes_stream()` 按网络分包返回字节，一个中文字符的 3~4 个字节
//! 可能被切到两个 chunk 里。若对每个 chunk 单独 `String::from_utf8_lossy`，
//! 半个汉字会变成 U+FFFD，并在后续不断累积成乱码。
//! 本解码器保留末尾未完成的字节序列，等下一个 chunk 补齐后再解码。

/// 单次 push 内允许跳过的非法字节上限。超过后直接丢弃剩余 pending 并插入
/// 一个替换字符，避免畸形上游（如持续输出 0xFF）让本解码器成为 CPU 热点。
const MAX_INVALID_BYTES_PER_PUSH: usize = 64 * 1024;

#[derive(Default)]
pub struct Utf8StreamDecoder {
    pending: Vec<u8>,
    /// 本次 push 已跳过的非法字节数（每次 push 开头清零）。
    invalid_bytes: usize,
}

impl Utf8StreamDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// 追加一批字节，返回当前可以安全解码为 UTF-8 的文本。
    ///
    /// 关键：用只读游标 `offset` 遍历整个 pending，只在函数末尾一次 `drain(..offset)`。
    /// 旧实现每次发现非法字节都 `drain(..1)`，1MB 坏数据 = 100 万次 Vec 头部 memmove
    /// （平均半段）→ O(n²) 拷贝把 CPU 打满、界面假死。现在总 memmove 只有一次。
    pub fn push(&mut self, chunk: &[u8]) -> String {
        self.invalid_bytes = 0;
        self.pending.extend_from_slice(chunk);
        let mut out = String::new();
        let mut offset = 0usize;
        let total = self.pending.len();

        while offset < total {
            match std::str::from_utf8(&self.pending[offset..]) {
                Ok(text) => {
                    out.push_str(text);
                    offset = total;
                    break;
                }
                Err(err) => {
                    let valid = err.valid_up_to();
                    if valid > 0 {
                        // `valid_up_to()` 之前的字节已由标准库确认是合法 UTF-8。
                        let text = std::str::from_utf8(&self.pending[offset..offset + valid])
                            .expect("valid_up_to() prefix must be valid UTF-8");
                        out.push_str(text);
                        offset += valid;
                    }
                    match err.error_len() {
                        // 序列在末尾被截断：保留残字节，等下一个 chunk 补齐。
                        None => break,
                        // 真正的非法序列：游标一次跳过整段（error_len 是非法序列长度，
                        // 1~3 字节），不做任何 memmove。
                        Some(len) => {
                            let skip = len.min(total - offset).max(1);
                            self.invalid_bytes = self.invalid_bytes.saturating_add(skip);
                            offset += skip;
                            out.push('\u{FFFD}');
                            // 单次 push 非法字节超上限：剩余整段丢弃，避免畸形上游
                            // 产生海量替换字符或让循环空转。
                            if self.invalid_bytes >= MAX_INVALID_BYTES_PER_PUSH {
                                offset = total;
                                break;
                            }
                        }
                    }
                }
            }
        }

        // 唯一一次 memmove：把已处理的字节整体移出，保留末尾未完成的 UTF-8 残字节。
        if offset > 0 {
            self.pending.drain(..offset);
        }
        out
    }
}

/// SSE 帧边界：同时识别 LF-LF 与 CRLF-CRLF。上游（部分 Python/Go 服务）
/// 用 CRLF 换行时，只找 `\n\n` 会永不命中，buffer 无限增长。
/// 返回 (边界起始位置, 边界字节长度)，无完整边界时返回 None。
pub fn find_frame_boundary(buf: &str) -> Option<(usize, usize)> {
    let lf = buf.find("\n\n").map(|p| (p, 2usize));
    let crlf = buf.find("\r\n\r\n").map(|p| (p, 4usize));
    match (lf, crlf) {
        (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reassembles_chinese_split_at_every_byte_boundary() {
        let original = "你好，世界！ForU 本地模型";
        for split in 0..original.len() {
            let mut decoder = Utf8StreamDecoder::new();
            let mut got = decoder.push(&original.as_bytes()[..split]);
            got.push_str(&decoder.push(&original.as_bytes()[split..]));
            assert_eq!(got, original, "split at byte {split}");
        }
    }

    #[test]
    fn reassembles_json_line_split_inside_multibyte_char() {
        let line = "{\"message\":{\"content\":\"支持中文\"}}\n";
        let bytes = line.as_bytes();
        // 把切点放在“支”的第一个字节之后。
        let split = bytes
            .windows("支".len())
            .position(|w| w == "支".as_bytes())
            .unwrap()
            + 1;
        let mut decoder = Utf8StreamDecoder::new();
        let mut got = decoder.push(&bytes[..split]);
        got.push_str(&decoder.push(&bytes[split..]));
        assert_eq!(got, line);
    }

    #[test]
    fn keeps_incomplete_tail_until_next_chunk() {
        let mut decoder = Utf8StreamDecoder::new();
        assert_eq!(decoder.push(&"你".as_bytes()[..2]), "");
        assert_eq!(decoder.push(&"你".as_bytes()[2..]), "你");
    }

    #[test]
    fn replaces_genuinely_invalid_bytes() {
        let mut decoder = Utf8StreamDecoder::new();
        let got = decoder.push(&[0xE4, 0xBD, 0xFF, 0xA0]);
        assert!(got.contains('\u{FFFD}'));
    }

    #[test]
    fn frame_boundary_detects_lf_and_crlf() {
        assert_eq!(find_frame_boundary("data: a\n\ndata: b"), Some((7, 2)));
        assert_eq!(find_frame_boundary("data: a\r\n\r\ndata: b"), Some((7, 4)));
        // 没有完整边界时不切分。
        assert_eq!(find_frame_boundary("data: a\r\n"), None);
    }

    #[test]
    fn huge_invalid_chunk_is_bounded() {
        // 1MB 全非法字节：单次 push 的非法字节上限应触发整段丢弃，
        // 不会产生 100 万个替换字符，也不会因逐字节 drain 退化成 O(n²)。
        let mut decoder = Utf8StreamDecoder::new();
        let got = decoder.push(&vec![0xFFu8; 1024 * 1024]);
        // 上限 64 KiB：最多约 64K 个替换字符，而不是 100 万个。
        let count = got.chars().count();
        assert!(count <= MAX_INVALID_BYTES_PER_PUSH + 1, "替换字符数量应有界: {count}");
        assert!(got.contains('\u{FFFD}'));
    }

    #[test]
    fn multibyte_invalid_sequence_skipped_whole() {
        // 0xE4 0xBD 是一个被截断的合法前缀，补 0x20(空格) 后整段非法：
        // error_len=2，应一次跳过 2 字节，而不是逐字节 drain 导致重复扫描。
        let mut decoder = Utf8StreamDecoder::new();
        let got = decoder.push(&[0xE4, 0xBD, 0x20, b'A']);
        // 0xE4 0xBD 是无效序列（0x20 非续字节），整段跳过；空格与 A 保留。
        assert_eq!(got, "\u{FFFD} A");
    }
}
