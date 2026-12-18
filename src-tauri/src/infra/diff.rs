//! 检查点之间的结构化文本 diff。
//!
//! 检查点快照是整目录文本，前端只需要拿到「哪些文件、哪些行变了」，
//! 而不是两份 16MB 的原文。这里用纯 Rust 实现行级 diff，不引入新依赖：
//! 1. 先剥掉公共前缀/后缀，绝大多数 Agent 回合只剩下几十行需要比较；
//! 2. 中间段做 LCS 动态规划，用扁平矩阵控制内存；
//! 3. 超大中间段降级为「整段删除 + 整段新增」并标记 truncated，
//!    避免 O(n*m) 把 UI 线程阻塞住；
//! 4. 把变化行按上下文窗口合并成 hunk，前端可直接渲染统一/并排视图。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::checkpoint::CheckpointFile;

/// 单文件参与比较的最大行数；超过的部分不再比较，只做提示。
const MAX_LINES: usize = 4000;
/// LCS 矩阵最大单元格数；超过则降级为整段替换。
const MAX_LCS_CELLS: usize = 2_000_000;
/// 单个 hunk 前后保留的上下文行数。
const CONTEXT_LINES: usize = 3;
/// 单次对比最多返回的文件数。
const MAX_FILES: usize = 400;

/// 一行 diff。`old_line` / `new_line` 为 1-based，删除或新增侧为 None。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffLine {
    /// ctx / add / del。
    pub kind: String,
    /// 不含行尾换行的正文。
    pub text: String,
    pub old_line: Option<usize>,
    pub new_line: Option<usize>,
}

/// 一个改动块（类似 git hunk）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffHunk {
    /// `@@ -a,b +c,d @@`
    pub header: String,
    pub old_start: usize,
    pub old_count: usize,
    pub new_start: usize,
    pub new_count: usize,
    pub lines: Vec<DiffLine>,
    pub added: usize,
    pub removed: usize,
}

/// 单个文件的 diff。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointFileDiff {
    pub path: String,
    /// added / removed / modified。
    pub kind: String,
    pub added: usize,
    pub removed: usize,
    pub hunks: Vec<DiffHunk>,
    /// 文件过大或差异过大时为真，hunk 不完整。
    pub truncated: bool,
    pub note: String,
}

/// 两个快照之间的完整对比结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointDiff {
    pub from_id: String,
    pub from_label: String,
    pub to_id: String,
    pub to_label: String,
    pub files: Vec<CheckpointFileDiff>,
    pub file_count: usize,
    pub added: usize,
    pub removed: usize,
    pub truncated: bool,
}

fn split_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    text.split_inclusive('\n')
        .map(|line| line.trim_end_matches(['\n', '\r']))
        .collect()
}

/// 剥掉公共前后缀，返回中间段的起止下标。
fn common_edges(old: &[&str], new: &[&str]) -> (usize, usize) {
    let mut prefix = 0;
    while prefix < old.len() && prefix < new.len() && old[prefix] == new[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < old.len() - prefix
        && suffix < new.len() - prefix
        && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix]
    {
        suffix += 1;
    }
    (prefix, suffix)
}

#[derive(Clone, Copy)]
enum Op<'a> {
    Same(&'a str),
    Add(&'a str),
    Del(&'a str),
}

/// 中间段的 LCS。超预算时降级为「先删后增」。
fn middle_ops<'a>(old: &'a [&'a str], new: &'a [&'a str]) -> (Vec<Op<'a>>, bool) {
    if old.is_empty() && new.is_empty() {
        return (Vec::new(), false);
    }
    if old.is_empty() {
        return (new.iter().map(|line| Op::Add(*line)).collect(), false);
    }
    if new.is_empty() {
        return (old.iter().map(|line| Op::Del(*line)).collect(), false);
    }
    if old.len().saturating_mul(new.len()) > MAX_LCS_CELLS {
        let mut ops = Vec::with_capacity(old.len() + new.len());
        ops.extend(old.iter().map(|line| Op::Del(*line)));
        ops.extend(new.iter().map(|line| Op::Add(*line)));
        return (ops, true);
    }

    let n = old.len();
    let m = new.len();
    let width = m + 1;
    let mut dp = vec![0u32; (n + 1) * width];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i * width + j] = if old[i] == new[j] {
                dp[(i + 1) * width + j + 1] + 1
            } else {
                dp[(i + 1) * width + j].max(dp[i * width + j + 1])
            };
        }
    }
    let mut ops = Vec::with_capacity(n + m);
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if old[i] == new[j] {
            ops.push(Op::Same(old[i]));
            i += 1;
            j += 1;
        } else if dp[(i + 1) * width + j] >= dp[i * width + j + 1] {
            ops.push(Op::Del(old[i]));
            i += 1;
        } else {
            ops.push(Op::Add(new[j]));
            j += 1;
        }
    }
    ops.extend(old[i..].iter().map(|line| Op::Del(*line)));
    ops.extend(new[j..].iter().map(|line| Op::Add(*line)));
    (ops, false)
}

/// 行级 diff。返回带行号的完整序列（含上下文）。
fn line_diff(old_text: &str, new_text: &str) -> (Vec<DiffLine>, bool) {
    let old_lines = split_lines(old_text);
    let new_lines = split_lines(new_text);
    let truncated = old_lines.len() > MAX_LINES || new_lines.len() > MAX_LINES;
    let old_slice = &old_lines[..old_lines.len().min(MAX_LINES)];
    let new_slice = &new_lines[..new_lines.len().min(MAX_LINES)];
    let (prefix, suffix) = common_edges(old_slice, new_slice);

    let mut out = Vec::with_capacity(old_lines.len() + new_lines.len());
    let mut old_no = 1usize;
    let mut new_no = 1usize;
    // 公共前缀
    for line in &old_slice[..prefix] {
        out.push(DiffLine {
            kind: "ctx".into(),
            text: (*line).to_string(),
            old_line: Some(old_no),
            new_line: Some(new_no),
        });
        old_no += 1;
        new_no += 1;
    }
    let old_mid = &old_slice[prefix..old_slice.len() - suffix];
    let new_mid = &new_slice[prefix..new_slice.len() - suffix];
    let (ops, lcs_fallback) = middle_ops(old_mid, new_mid);
    for op in ops {
        match op {
            Op::Same(text) => {
                out.push(DiffLine {
                    kind: "ctx".into(),
                    text: text.to_string(),
                    old_line: Some(old_no),
                    new_line: Some(new_no),
                });
                old_no += 1;
                new_no += 1;
            }
            Op::Del(text) => {
                out.push(DiffLine {
                    kind: "del".into(),
                    text: text.to_string(),
                    old_line: Some(old_no),
                    new_line: None,
                });
                old_no += 1;
            }
            Op::Add(text) => {
                out.push(DiffLine {
                    kind: "add".into(),
                    text: text.to_string(),
                    old_line: None,
                    new_line: Some(new_no),
                });
                new_no += 1;
            }
        }
    }
    // 公共后缀
    for line in &old_slice[old_slice.len() - suffix..] {
        out.push(DiffLine {
            kind: "ctx".into(),
            text: (*line).to_string(),
            old_line: Some(old_no),
            new_line: Some(new_no),
        });
        old_no += 1;
        new_no += 1;
    }
    (out, truncated || lcs_fallback)
}

/// 把完整行序列切成若干带上下文的 hunk。
fn group_hunks(lines: &[DiffLine], context: usize) -> Vec<DiffHunk> {
    let changes: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.kind != "ctx")
        .map(|(index, _)| index)
        .collect();
    if changes.is_empty() {
        return Vec::new();
    }
    // 每个变化行向两侧扩 context，重叠区间直接合并。
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for index in changes {
        let start = index.saturating_sub(context);
        let end = (index + context + 1).min(lines.len());
        if let Some(last) = ranges.last_mut() {
            if start <= last.1 {
                last.1 = last.1.max(end);
                continue;
            }
        }
        ranges.push((start, end));
    }
    ranges
        .into_iter()
        .map(|(start, end)| {
            let slice = &lines[start..end];
            let old_numbers: Vec<usize> = slice.iter().filter_map(|line| line.old_line).collect();
            let new_numbers: Vec<usize> = slice.iter().filter_map(|line| line.new_line).collect();
            let old_start = old_numbers.first().copied().unwrap_or(0);
            let new_start = new_numbers.first().copied().unwrap_or(0);
            let old_count = old_numbers.len();
            let new_count = new_numbers.len();
            let added = slice.iter().filter(|line| line.kind == "add").count();
            let removed = slice.iter().filter(|line| line.kind == "del").count();
            DiffHunk {
                header: format!("@@ -{old_start},{old_count} +{new_start},{new_count} @@"),
                old_start,
                old_count,
                new_start,
                new_count,
                lines: slice.to_vec(),
                added,
                removed,
            }
        })
        .collect()
}

/// P3.2 B5：对单份前后文本做行级 diff，返回带行号的 hunk 列表。
///
/// 供 file_diff 在采集时复用同一套 LCS 算法与体积/行数保护，避免另起炉灶。
pub fn hunks_for_text(old_text: &str, new_text: &str) -> (Vec<DiffHunk>, bool) {
    let (lines, over_limit) = line_diff(old_text, new_text);
    if !lines.iter().any(|line| line.kind != "ctx") {
        return (Vec::new(), over_limit);
    }
    (group_hunks(&lines, CONTEXT_LINES), over_limit)
}

/// 对比两个快照。`from` 是旧状态，`to` 是新状态。
pub fn compare(
    from: &[CheckpointFile],
    from_id: &str,
    from_label: &str,
    to: &[CheckpointFile],
    to_id: &str,
    to_label: &str,
) -> CheckpointDiff {
    let left: BTreeMap<&str, &str> = from
        .iter()
        .map(|file| (file.path.as_str(), file.content.as_str()))
        .collect();
    let right: BTreeMap<&str, &str> = to
        .iter()
        .map(|file| (file.path.as_str(), file.content.as_str()))
        .collect();
    let mut files = Vec::new();
    let mut added = 0usize;
    let mut removed = 0usize;
    let mut truncated = false;

    for (path, old_content) in &left {
        match right.get(path) {
            None => {
                if files.len() >= MAX_FILES {
                    truncated = true;
                    continue;
                }
                let lines: Vec<&str> = split_lines(old_content);
                let count = lines.len();
                removed += count;
                // 整文件删除也给出可展开的行，方便确认删掉的内容。
                let marked: Vec<DiffLine> = lines
                    .iter()
                    .enumerate()
                    .map(|(index, text)| DiffLine {
                        kind: "del".into(),
                        text: (*text).to_string(),
                        old_line: Some(index + 1),
                        new_line: None,
                    })
                    .collect();
                let hunks = group_hunks(&marked, CONTEXT_LINES);
                files.push(CheckpointFileDiff {
                    path: (*path).to_string(),
                    kind: "removed".into(),
                    added: 0,
                    removed: count,
                    hunks,
                    truncated: count > MAX_LINES,
                    note: "这个文件在起点存在、终点已被删除".into(),
                });
            }
            Some(new_content) if old_content != new_content => {
                if files.len() >= MAX_FILES {
                    truncated = true;
                    continue;
                }
                let (lines, over_limit) = line_diff(old_content, new_content);
                let file_added = lines.iter().filter(|line| line.kind == "add").count();
                let file_removed = lines.iter().filter(|line| line.kind == "del").count();
                added += file_added;
                removed += file_removed;
                let hunks = group_hunks(&lines, CONTEXT_LINES);
                files.push(CheckpointFileDiff {
                    path: (*path).to_string(),
                    kind: "modified".into(),
                    added: file_added,
                    removed: file_removed,
                    hunks,
                    truncated: over_limit,
                    note: if over_limit {
                        "文件过大或差异过多，diff 已降级为整段替换".into()
                    } else {
                        String::new()
                    },
                });
            }
            _ => {}
        }
    }
    for (path, new_content) in &right {
        if left.contains_key(path) {
            continue;
        }
        if files.len() >= MAX_FILES {
            truncated = true;
            continue;
        }
        let lines: Vec<&str> = split_lines(new_content);
        let count = lines.len();
        added += count;
        let marked: Vec<DiffLine> = lines
            .iter()
            .enumerate()
            .map(|(index, text)| DiffLine {
                kind: "add".into(),
                text: (*text).to_string(),
                old_line: None,
                new_line: Some(index + 1),
            })
            .collect();
        let hunks = group_hunks(&marked, CONTEXT_LINES);
        files.push(CheckpointFileDiff {
            path: (*path).to_string(),
            kind: "added".into(),
            added: count,
            removed: 0,
            hunks,
            truncated: count > MAX_LINES,
            note: "这个文件在起点不存在，是之后新增的".into(),
        });
    }

    CheckpointDiff {
        from_id: from_id.to_string(),
        from_label: from_label.to_string(),
        to_id: to_id.to_string(),
        to_label: to_label.to_string(),
        file_count: files.len(),
        added,
        removed,
        truncated,
        files,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(files: &[(&str, &str)]) -> Vec<CheckpointFile> {
        files
            .iter()
            .map(|(path, content)| CheckpointFile {
                path: (*path).to_string(),
                content: (*content).to_string(),
            })
            .collect()
    }

    #[test]
    fn line_diff_identifies_changed_lines() {
        let old = "fn a() {\n  let x = 1;\n}\n\nfn b() {}\n";
        let new = "fn a() {\n  let x = 2;\n}\n\nfn b() {}\n";
        let (lines, truncated) = line_diff(old, new);
        assert!(!truncated);
        assert_eq!(lines.iter().filter(|l| l.kind == "del").count(), 1);
        assert_eq!(lines.iter().filter(|l| l.kind == "add").count(), 1);
        assert_eq!(lines.iter().filter(|l| l.kind == "ctx").count(), 4);
        let del = lines.iter().find(|l| l.kind == "del").unwrap();
        let add = lines.iter().find(|l| l.kind == "add").unwrap();
        assert_eq!(del.old_line, Some(2));
        assert_eq!(del.new_line, None);
        assert_eq!(add.new_line, Some(2));
        assert_eq!(add.old_line, None);
    }

    #[test]
    fn line_diff_handles_insert_and_delete_only() {
        let (lines, _) = line_diff("a\nb\nc\n", "a\nb\nx\nc\n");
        assert_eq!(lines.iter().filter(|l| l.kind == "add").count(), 1);
        assert_eq!(lines.iter().filter(|l| l.kind == "del").count(), 0);
        let (lines, _) = line_diff("a\nb\nc\n", "a\nc\n");
        assert_eq!(lines.iter().filter(|l| l.kind == "del").count(), 1);
        assert_eq!(lines.iter().filter(|l| l.kind == "add").count(), 0);
    }

    #[test]
    fn hunks_split_far_apart_changes() {
        let old: String = (0..40).map(|i| format!("line {i}\n")).collect();
        let new: String = (0..40)
            .map(|i| if i == 2 || i == 36 { format!("changed {i}\n") } else { format!("line {i}\n") })
            .collect();
        let (lines, _) = line_diff(&old, &new);
        let hunks = group_hunks(&lines, CONTEXT_LINES);
        assert_eq!(hunks.len(), 2, "hunks={hunks:?}");
        assert!(hunks[0].header.contains("-1,"));
        assert!(hunks[1].header.contains("+34,"));
    }

    #[test]
    fn compare_classifies_added_removed_modified() {
        let from = snapshot(&[
            ("src/a.rs", "fn a() {}\n"),
            ("src/gone.rs", "bye\n"),
            ("README.md", "# T\n"),
        ]);
        let to = snapshot(&[
            ("src/a.rs", "fn a() { let x = 1; }\n"),
            ("src/new.rs", "hi\n"),
            ("README.md", "# T\n"),
        ]);
        let diff = compare(&from, "cp-1", "first", &to, "cp-2", "second");
        assert_eq!(diff.file_count, 3);
        assert_eq!(diff.files.len(), 3);
        let kinds: Vec<&str> = diff.files.iter().map(|f| f.kind.as_str()).collect();
        assert!(kinds.contains(&"modified"));
        assert!(kinds.contains(&"added"));
        assert!(kinds.contains(&"removed"));
        assert_eq!(diff.from_label, "first");
        assert_eq!(diff.to_id, "cp-2");
    }

    #[test]
    fn oversized_middle_falls_back_without_panicking() {
        let old: String = (0..1500).map(|i| format!("old {i}\n")).collect();
        let new: String = (0..1500).map(|i| format!("new {i}\n")).collect();
        let (lines, truncated) = line_diff(&old, &new);
        assert!(truncated);
        assert_eq!(lines.iter().filter(|l| l.kind == "del").count(), 1500);
        assert_eq!(lines.iter().filter(|l| l.kind == "add").count(), 1500);
        assert!(!group_hunks(&lines, CONTEXT_LINES).is_empty());
    }
}
