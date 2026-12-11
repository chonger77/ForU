//! 附件解析、分块与本地词法/哈希向量（RAG 全程本地，无云调用）。

use std::hash::Hasher;

use crate::infra::fast_hash::{fast_map_with_capacity, FastMap};
use std::path::Path;

use rusqlite::Connection;

use crate::constants::{RAG_CHUNK_CHARS, RAG_CHUNK_OVERLAP};
use crate::error::{AppError, AppResult};
use crate::infra::fsutil::{now_ms, safe_file_name};
use crate::infra::store;
use crate::types::AttachmentRecord;

/// 单个附件读取上限（8 MiB），防止误拖大文件卡住 UI。
const MAX_TEXT_BYTES: u64 = 8 * 1024 * 1024;
/// 哈希向量维度。
const EMBED_DIM: usize = 256;

pub fn guess_mime(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("md") | Some("markdown") => "text/markdown",
        Some("json") => "application/json",
        Some("csv") => "text/csv",
        Some("html") | Some("htm") => "text/html",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("pdf") => "application/pdf",
        _ => "text/plain",
    }
}

pub fn is_supported_text(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("txt")
            | Some("md")
            | Some("markdown")
            | Some("json")
            | Some("csv")
            | Some("log")
            | Some("toml")
            | Some("yaml")
            | Some("yml")
            | Some("rs")
            | Some("ts")
            | Some("tsx")
            | Some("js")
            | Some("jsx")
            | Some("py")
            | Some("go")
            | Some("java")
            | Some("c")
            | Some("h")
            | Some("cpp")
            | Some("css")
            | Some("html")
    )
}

pub fn is_image(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("png") | Some("jpg") | Some("jpeg") | Some("gif") | Some("webp")
    )
}

pub fn extract_text(path: &Path) -> AppResult<String> {
    if !is_supported_text(path) {
        return Err(AppError::Config(format!(
            "暂不支持解析 {}，请使用 txt / md / json / csv / 代码等纯文本附件",
            path.extension().and_then(|e| e.to_str()).unwrap_or("该类型")
        )));
    }
    let meta = std::fs::metadata(path)?;
    if meta.len() > MAX_TEXT_BYTES {
        return Err(AppError::Config(format!(
            "附件超过 {} MB，请拆分后再导入",
            MAX_TEXT_BYTES / 1024 / 1024
        )));
    }
    let bytes = std::fs::read(path)?;
    let text = String::from_utf8_lossy(&bytes).to_string();
    if text.trim().is_empty() {
        return Err(AppError::Config("附件内容为空".into()));
    }
    Ok(text)
}

/// 单调前进的字符游标：把「字符序号」映射为字节偏移。
///
/// `chunk_text` 需要按字符序号定位，但文本可能长达数 MB。展开成 `Vec<char>`
/// 会占用数倍内存（8 MB 的 ASCII 文件就是 32 MB 的 char 数组），
/// 改成按需扫描并只保留当前位置即可，额外内存降到块级。
struct CharCursor {
    /// 已越过的字符数，即下一个待读字符的序号。
    idx: usize,
    /// 下一个待读字符的字节偏移。
    byte: usize,
}

impl CharCursor {
    fn new() -> Self {
        Self { idx: 0, byte: 0 }
    }

    /// 推进到第 `target` 个字符（0-based），返回其字节偏移。
    ///
    /// 只会前进不后退，因此多次调用累计扫描量为 O(文本长度)。
    fn seek(&mut self, s: &str, target: usize) -> usize {
        while self.idx < target {
            match s[self.byte..].chars().next() {
                Some(ch) => {
                    self.byte += ch.len_utf8();
                    self.idx += 1;
                }
                None => break,
            }
        }
        self.byte
    }
}

/// 句子边界字符（切块时优先在这些位置断开）。
#[inline]
fn is_boundary(c: char) -> bool {
    matches!(c, '\n' | '。' | '！' | '？' | '.' | '!' | '?')
}

/// 在字节区间 `[floor_byte, hard_byte)` 内找**最后一个**句子边界字符。
/// 返回 (字符序号, 字节偏移, 字节长度)。
fn last_boundary(
    s: &str,
    floor_byte: usize,
    hard_byte: usize,
    floor_char: usize,
) -> Option<(usize, usize, usize)> {
    let mut found = None;
    let mut char_idx = floor_char;
    for (off, ch) in s[floor_byte..hard_byte].char_indices() {
        if is_boundary(ch) {
            found = Some((char_idx, floor_byte + off, ch.len_utf8()));
        }
        char_idx += 1;
    }
    found
}

/// 按字符切块，尽量落在段落/句号边界，块间保留重叠。
///
/// 切块规则与历史实现完全一致（同样的块边界、同样的重叠、同样的 trim 行为），
/// 只是把「整篇展开成字符数组」换成按需扫描，额外内存从 O(文本长度) 降到 O(块大小)。
pub fn chunk_text(text: &str) -> Vec<String> {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let total_chars = normalized.chars().count();
    if total_chars == 0 {
        return Vec::new();
    }

    let mut chunks = Vec::new();
    // 三个游标各自单调前进：起点、硬边界、候选区间下界。
    let mut start_cursor = CharCursor::new();
    let mut hard_cursor = CharCursor::new();
    let mut floor_cursor = CharCursor::new();
    let mut start = 0usize;

    while start < total_chars {
        let hard_end = (start + RAG_CHUNK_CHARS).min(total_chars);
        let start_byte = start_cursor.seek(&normalized, start);
        let hard_byte = hard_cursor.seek(&normalized, hard_end);

        let mut end_byte = hard_byte;
        let mut end_char = hard_end;
        if hard_end < total_chars {
            let floor = hard_end.saturating_sub(RAG_CHUNK_OVERLAP).max(start + 1);
            let floor_byte = floor_cursor.seek(&normalized, floor);
            if let Some((char_idx, byte, len)) = last_boundary(&normalized, floor_byte, hard_byte, floor) {
                end_byte = byte + len;
                end_char = char_idx + 1;
            }
        }

        let piece = normalized[start_byte..end_byte].trim();
        if !piece.is_empty() {
            chunks.push(piece.to_string());
        }
        if end_char >= total_chars {
            break;
        }
        start = end_char.saturating_sub(RAG_CHUNK_OVERLAP).max(start + 1);
    }
    chunks
}

// ---------- 三元组词袋 ----------
//
// 词袋的键过去是 `String`（每个三元组单独分配一次堆内存）。检索时每条分块都要
// 重新统计一次词袋，一��� 800 字符的分块就是 800 次 String 分配 + HashMap 插入，
// 上千条分块时分配次数上百万，是 RAG 召回耗时的主因。
//
// 改为把 3 个 Unicode 码点按位段打包进一个 u64：码点上限 U+10FFFF 只需 21 bit，
// 三个码点共 63 bit，位段互不重叠 ⇒ 键与「三元组内容」严格一一对应，不存在碰撞，
// 且每个三元组零分配。

/// 位段宽度：单个 Unicode 码点占 21 bit。
const KEY_CHAR_BITS: u32 = 21;
/// 单个码点的位掩码。
const KEY_CHAR_MASK: u64 = (1u64 << KEY_CHAR_BITS) - 1;
/// 短文本标记位（归一化后不足 3 个字符）。置位后与三元组键空间不相交。
const KEY_SHORT_FLAG: u64 = 1u64 << 63;
/// 长度为 1 的短文本标记位。
const KEY_LEN1_FLAG: u64 = 1u64 << 62;

/// 参与三元组的字符判定（与历史实现保持一致）。
#[inline]
fn is_gram_char(c: char) -> bool {
    c.is_alphanumeric() || ('\u{4e00}'..='\u{9fff}').contains(&c)
}

/// 把 3 个码点打包成一个键。
#[inline]
fn pack3(a: u32, b: u32, c: u32) -> u64 {
    ((a as u64) << (KEY_CHAR_BITS * 2)) | ((b as u64) << KEY_CHAR_BITS) | (c as u64)
}

/// 把 1~2 个码点打包成一个键（短文本兜底）。
#[inline]
fn pack_short(chars: &[u32]) -> u64 {
    match chars.len() {
        1 => KEY_SHORT_FLAG | KEY_LEN1_FLAG | chars[0] as u64,
        2 => KEY_SHORT_FLAG | ((chars[0] as u64) << KEY_CHAR_BITS) | chars[1] as u64,
        _ => unreachable!("pack_short 只接受 1~2 个字符"),
    }
}

/// 从紧凑键还原原始 UTF-8 字节。
///
/// 历史实现用 `String` 作为键并对字符串内容做 SipHash。哈希桶由字节决定，
/// 因此这里必须还原出**完全相同的字节序列**，否则已入库的历史向量会与新算出的
/// 查询向量落在不同的哈希空间里，语义召回会失效。
fn key_bytes(key: u64) -> ([u8; 12], usize) {
    let mut buf = [0u8; 12];
    let mut len = 0usize;
    let push = |cp: u64, buf: &mut [u8; 12], len: &mut usize| {
        let Some(ch) = char::from_u32(cp as u32) else {
            return;
        };
        let mut tmp = [0u8; 4];
        let s = ch.encode_utf8(&mut tmp);
        buf[*len..*len + s.len()].copy_from_slice(s.as_bytes());
        *len += s.len();
    };
    if key & KEY_SHORT_FLAG != 0 {
        if key & KEY_LEN1_FLAG != 0 {
            push(key & KEY_CHAR_MASK, &mut buf, &mut len);
        } else {
            push((key >> KEY_CHAR_BITS) & KEY_CHAR_MASK, &mut buf, &mut len);
            push(key & KEY_CHAR_MASK, &mut buf, &mut len);
        }
    } else {
        push((key >> (KEY_CHAR_BITS * 2)) & KEY_CHAR_MASK, &mut buf, &mut len);
        push((key >> KEY_CHAR_BITS) & KEY_CHAR_MASK, &mut buf, &mut len);
        push(key & KEY_CHAR_MASK, &mut buf, &mut len);
    }
    (buf, len)
}

/// 判断文本是否含有需要特殊小写化处理的字符。
///
/// `str::to_lowercase()` 会做完整的字形簇切分（grapheme segmentation），
/// 这是 RAG 召回热路径上最贵的一步。它与「逐字符 `char::to_lowercase`」的差异
/// 只出现在希腊大写 Sigma（Σ）的 final sigma 词尾规则上（`ΑΣ` → `ας`，
/// 而逐字符得到 `ασ`）。因此文本里没有 Σ 时可以走廉价的逐字符路径，
/// 有则退回标准实现，保证结果完全一致。
fn needs_special_lowercase(text: &str) -> bool {
    text.contains('\u{03A3}')
}

/// 逐字符小写化（等价于 `str::to_lowercase`，前提是文本不含 Σ）。
///
/// ASCII 直接走 `to_ascii_lowercase`；其余非大写字符原样保留。
/// `lowercase_fast_path_matches_std` 用全码点遍历验证了这条路径与标准实现等价。
fn push_lowercased(out: &mut String, text: &str) {
    for c in text.chars() {
        if c.is_ascii() {
            out.push(c.to_ascii_lowercase());
        } else {
            // 非 ASCII 一律走 `char::to_lowercase`：它覆盖大写、标题大小写（ǅ / ᾈ）
            // 等所有需要映射的字符，与标准实现在单字符上完全一致
            // （`lowercase_fast_path_matches_std` 用全码点遍历验证过）。
            for lowered in c.to_lowercase() {
                out.push(lowered);
            }
        }
    }
}

/// 统计归一化文本的三元组词袋。
///
/// 键为 64 bit 紧凑码（见 pack3），与旧的 String 键一一对应，
/// 但每个三元组不再需要分配一个 String。
pub fn trigram_counts(text: &str) -> FastMap<u64, f32> {
    let mut map = fast_map_with_capacity(text.len() / 3 + 8);
    let mut buf = String::with_capacity(text.len());
    count_trigrams_into(text, &mut map, &mut buf);
    map
}

/// 复用调用方提供的 map 与缓冲区统计三元组词袋（先清空再写入）。
///
/// 检索热路径会对每条分块调用一次，复用同一个 map 可把分块级分配降到零。
pub fn count_trigrams_into(text: &str, map: &mut FastMap<u64, f32>, buf: &mut String) {
    map.clear();
    // 与历史实现一致：先整体小写化再取字符窗口。
    buf.clear();
    if needs_special_lowercase(text) {
        buf.push_str(&text.to_lowercase());
    } else {
        push_lowercased(buf, text);
    }
    let mut window = [0u32; 3];
    let mut filled = 0usize;
    let mut total = 0usize;
    let mut head = [0u32; 2];
    for c in buf.chars() {
        if !is_gram_char(c) {
            continue;
        }
        if total < 2 {
            head[total] = c as u32;
        }
        total += 1;
        window[filled] = c as u32;
        filled += 1;
        if filled == 3 {
            let key = pack3(window[0], window[1], window[2]);
            *map.entry(key).or_insert(0.0) += 1.0;
            window[0] = window[1];
            window[1] = window[2];
            filled = 2;
        }
    }
    // 归一化后不足 3 个字符时，整段作为一个键（与历史实现一致）。
    if total > 0 && total < 3 {
        map.insert(pack_short(&head[..total]), 1.0);
    }
}

/// 确定性哈希向量，作为无 embedding 模型时的本地兜底。
///
/// 桶分配沿用历史口径：`DefaultHasher`(SipHash-1-3，键 0/0) 对**字符串内容**
/// 求哈希，即 `write(bytes)` 后追加 `0xff`。紧凑键能还原出原始字节，
/// 所以新旧向量落在同一哈希空间，历史附件的向量依然可用。
pub fn hash_embedding(text: &str) -> Vec<f32> {
    let mut vec = vec![0f32; EMBED_DIM];
    for (key, count) in trigram_counts(text) {
        let (buf, len) = key_bytes(key);
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        hasher.write(&buf[..len]);
        hasher.write_u8(0xff);
        let bucket = (hasher.finish() as usize) % EMBED_DIM;
        vec[bucket] += count;
    }
    let norm: f32 = vec.iter().map(|v| v * v).sum::<f32>().sqrt();
    if norm > 0.0 {
        for v in vec.iter_mut() {
            *v /= norm;
        }
    }
    vec
}

/// 附件的「纯计算」产物：文件读、分块、向量化都已完成，只差写库。
/// 该结构不含连接，可在锁外构造后移入 db::call 的闭包。
pub struct PreparedAttachment {
    pub record: AttachmentRecord,
    /// (ord, chunk_text, embedding)：批量写库用的分块数据。
    pub chunks: Vec<(i64, String, Vec<f32>)>,
}

/// 锁外准备附件：读文件 + 分块 + 向量化，全程不碰 DB。
/// 8MB 文件的重活（读取/切分/哈希向量）在此完成，不占用 DB 全局锁。
pub fn prepare(session_id: &str, path: &Path) -> AppResult<PreparedAttachment> {
    if !path.exists() {
        return Err(AppError::Config(format!("文件不存在: {}", path.display())));
    }
    let meta = std::fs::metadata(path)?;
    let name = safe_file_name(path.file_name().and_then(|n| n.to_str()).unwrap_or("附件"));
    let mime = guess_mime(path).to_string();
    let record = AttachmentRecord {
        id: uuid::Uuid::new_v4().to_string(),
        session_id: session_id.to_string(),
        name,
        path: path.to_string_lossy().to_string(),
        mime,
        size_bytes: meta.len() as i64,
        created_at: now_ms(),
        chunk_count: 0,
    };

    let mut chunks = Vec::new();
    if is_supported_text(path) {
        let text = extract_text(path)?;
        for (ord, chunk) in chunk_text(&text).into_iter().enumerate() {
            let embedding = hash_embedding(&chunk);
            chunks.push((ord as i64, chunk, embedding));
        }
    }
    Ok(PreparedAttachment { record, chunks })
}

/// 锁内提交：只做 insert_attachment + 批量 insert_chunk，不含任何文件 IO 或向量计算。
pub fn commit(conn: &Connection, prepared: PreparedAttachment) -> AppResult<AttachmentRecord> {
    let PreparedAttachment { record, chunks } = prepared;
    store::insert_attachment(conn, &record)?;
    for (ord, chunk, embedding) in &chunks {
        store::insert_chunk(
            conn,
            &record.id,
            &record.session_id,
            *ord,
            chunk,
            Some(embedding),
        )?;
    }
    let chunk_count = chunks.len() as i64;
    Ok(AttachmentRecord {
        chunk_count,
        ..record
    })
}

/// 解析并入库附件（组合版本）：供 CLI / 测试使用。
/// GUI 命令应走 `prepare`（锁外）+ `commit`（锁内）分离路径，避免占锁做重计算。
#[allow(dead_code)]
pub fn ingest(conn: &Connection, session_id: &str, path: &Path) -> AppResult<AttachmentRecord> {
    let prepared = prepare(session_id, path)?;
    commit(conn, prepared)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 历史实现（字符串键词袋）—— 作为等价性基准保留。
    #[cfg(test)]
    fn trigrams_reference(text: &str) -> std::collections::HashMap<String, f32> {
        let normalized: Vec<char> = text
            .to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric() || ('\u{4e00}'..='\u{9fff}').contains(c))
            .collect();
        let mut map: std::collections::HashMap<String, f32> = std::collections::HashMap::new();
        if normalized.len() < 3 {
            if !normalized.is_empty() {
                let key: String = normalized.into_iter().collect();
                map.insert(key, 1.0);
            }
            return map;
        }
        for window in normalized.windows(3) {
            let key: String = window.iter().collect();
            *map.entry(key).or_insert(0.0) += 1.0;
        }
        map
    }

    /// 历史实现的哈希向量—— 作为等价性基准保留。
    #[cfg(test)]
    fn hash_embedding_reference(text: &str) -> Vec<f32> {
        let mut vec = vec![0f32; EMBED_DIM];
        for (gram, count) in trigrams_reference(text) {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            std::hash::Hash::hash(&gram, &mut hasher);
            let bucket = (hasher.finish() as usize) % EMBED_DIM;
            vec[bucket] += count;
        }
        let norm: f32 = vec.iter().map(|v| v * v).sum::<f32>().sqrt();
        if norm > 0.0 {
            for v in vec.iter_mut() {
                *v /= norm;
            }
        }
        vec
    }

    /// 历史实现的切块逻辑—— 作为等价性基准保留。
    #[cfg(test)]
    fn chunk_text_reference(text: &str) -> Vec<String> {
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let chars: Vec<char> = normalized.chars().collect();
        if chars.is_empty() {
            return Vec::new();
        }
        let mut chunks = Vec::new();
        let mut start = 0usize;
        while start < chars.len() {
            let hard_end = (start + RAG_CHUNK_CHARS).min(chars.len());
            let mut end = hard_end;
            if hard_end < chars.len() {
                let floor = hard_end.saturating_sub(RAG_CHUNK_OVERLAP).max(start + 1);
                for i in (floor..hard_end).rev() {
                    if matches!(chars[i], '\n' | '。' | '！' | '？' | '.' | '!' | '?') {
                        end = i + 1;
                        break;
                    }
                }
            }
            let piece: String = chars[start..end].iter().collect();
            let trimmed = piece.trim();
            if !trimmed.is_empty() {
                chunks.push(trimmed.to_string());
            }
            if end >= chars.len() {
                break;
            }
            start = end.saturating_sub(RAG_CHUNK_OVERLAP).max(start + 1);
        }
        chunks
    }

    /// 快速小写化路径必须与 `str::to_lowercase()` 完全等价。
    ///
    /// 遍历全部 Unicode 码点，逐个比对「廉价路径」与标准实现的结果。
    /// 唯一允许的差异是希腊大写 Sigma 的 final sigma 词尾规则——
    /// 那由 `needs_special_lowercase` 单独兜底（走标准实现）。
    #[test]
    fn lowercase_fast_path_matches_std() {
        let mut mismatches: Vec<(u32, String, String)> = Vec::new();
        for cp in 0u32..0x11_0000 {
            let Some(c) = char::from_u32(cp) else {
                continue;
            };
            let mut fast = String::new();
            push_lowercased(&mut fast, &c.to_string());
            let std_single = c.to_string().to_lowercase();
            if fast != std_single {
                mismatches.push((cp, fast, std_single));
            }
        }
        assert!(
            mismatches.is_empty(),
            "廉价小写化路径与标准实现不一致的码点: {mismatches:?}"
        );
    }

    /// final sigma 是标准实现与逐字符实现的唯一差异点，必须被兜底逻辑覆盖。
    #[test]
    fn final_sigma_is_routed_to_std_lowercase() {
        assert_eq!("ΑΣ".to_lowercase(), "ας");
        assert_eq!("ΣΑ".to_lowercase(), "σα");
        assert!(needs_special_lowercase("ΑΣ"));
        assert!(!needs_special_lowercase("本地大模型"));

        // 走兜底路径时结果必须与标准实现一致。
        let mut buf = String::new();
        buf.push_str(&"ΑΣ".to_lowercase());
        assert_eq!(buf, "ας");
    }

    /// 紧凑键必须与旧的字符串键构成一一映射（否则词袋语义会变）。
    #[test]
    fn packed_trigrams_match_string_keys() {
        let samples = [
            "本地大模型桌面客户端",
            "Hello World 123",
            "ab",
            "a",
            "",
            "!!!",
            "混合 mixed 内容 42",
            "ΣΊΣΥΦΟΣ Σ final sigma",
            "İstanbul 土耳其",
        ];
        for sample in samples {
            let reference = trigrams_reference(sample);
            let packed = trigram_counts(sample);
            assert_eq!(
                reference.len(),
                packed.len(),
                "键数量不一致: {sample:?}"
            );
            for (gram, count) in reference {
                let key = packed
                    .iter()
                    .find(|(k, _)| {
                        let (buf, len) = key_bytes(**k);
                        std::str::from_utf8(&buf[..len]).map(|s| s == gram).unwrap_or(false)
                    })
                    .map(|(_, v)| *v);
                assert_eq!(
                    Some(count),
                    key,
                    "计数不一致: {sample:?} gram={gram:?}"
                );
            }
        }
    }

    /// 哈希向量必须与历史实现**逐位相同**：已入库的历史向量依赖这一致性。
    #[test]
    fn hash_embedding_is_bit_identical_to_reference() {
        let samples = [
            "本地大模型桌面客户端通过统一的引擎适配层接入推理服务",
            "Hello World 123",
            "ab",
            "a",
            "",
            "!!!",
            "混合 mixed 内容 42",
            "ΣΊΣΥΦΟΣ Σ final sigma",
            "İstanbul 土耳其",
        ]
        .map(str::to_string);
        let samples = samples
            .into_iter()
            .chain(std::iter::once("重复词重复词重复词".repeat(200)))
            .collect::<Vec<String>>();
        for sample in samples {
            let reference = hash_embedding_reference(&sample);
            let actual = hash_embedding(&sample);
            assert_eq!(
                reference,
                actual,
                "哈希向量与历史实现不一致: {sample:.20?}"
            );
        }
    }

    /// 切块结果必须与历史实现逐块一致（块边界、重叠、trim 行为都不能变）。
    #[test]
    fn chunk_text_matches_reference_exactly() {
        let samples = vec![
            "第一段内容。".repeat(300),
            "短文本".to_string(),
            String::new(),
            "没有句子标点的超长文本".repeat(500),
            "带换行\n的行".repeat(400),
            "混合 ASCII 与中文 with mixed content".repeat(120),
            "x".repeat(RAG_CHUNK_CHARS * 3),
        ];
        for sample in samples {
            assert_eq!(
                chunk_text_reference(&sample),
                chunk_text(&sample),
                "切块结果不一致: {:.20?}",
                sample
            );
        }
    }

    #[test]
    fn chunking_is_bounded_and_overlaps() {
        let text = "第一段内容。".repeat(300);
        let chunks = chunk_text(&text);
        assert!(chunks.len() > 1);
        for chunk in &chunks {
            assert!(chunk.chars().count() <= RAG_CHUNK_CHARS + 8);
        }
    }

    #[test]
    fn embedding_is_unit_norm() {
        let v = hash_embedding("本地大模型桌面客户端");
        let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-3);
    }
}
