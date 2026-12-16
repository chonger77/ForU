//! 项目记忆：把跨会话有用的约定、决策与踩坑沉淀到工作区里的 `.foru/MEMORY.md`。
//!
//! 与 AGENTS.md / .foru/rules 的分工：
//! - 规则文件由人手写，是「必须遵守的规范」；
//! - 记忆由智能体在干活过程中写入，是「上次为什么这么改、哪里不能动」这类上下文。
//!
//! 文件就在项目里、纯 Markdown，用户随时能看、能改、能删；每轮随 system prompt
//! 注入，因此换会话、重启应用都不会丢。写入采用原子替换，条目去重且有上限。

use std::path::PathBuf;

use serde_json::{Value, json};

use crate::error::{AppError, AppResult};
use crate::infra::fsutil;

use super::workspace::Workspace;

/// 相对工作区的记忆文件路径。
pub const MEMORY_REL: &str = ".foru/MEMORY.md";

/// 把 `.foru/` 加入工作区的 git 本地排除列表，避免记忆文件以未跟踪文件
/// 出现在 `git status`、被误提交或与团队产生冲突。
///
/// 写 `.git/info/exclude` 而不是共享的 `.gitignore`：记忆是本机的私有上下文，
/// 不应污染仓库对所有人可见的忽略规则。幂等，失败静默——这是便利功能。
/// 只在确实存在 `.git` 目录时写（普通文件夹无此目录）。
pub fn ensure_git_excluded(ws: &Workspace) {
    let git_dir = ws.root.join(".git");
    if !git_dir.is_dir() {
        return;
    }
    let exclude = git_dir.join("info").join("exclude");
    let marker = "\n# ForU 本地项目记忆（由应用自动维护）\n.foru/\n";
    let existing = std::fs::read_to_string(&exclude).unwrap_or_default();
    if existing.contains("\n.foru/\n") || existing.trim_end().ends_with(".foru/") {
        return;
    }
    if let Some(parent) = exclude.parent() {
        if std::fs::create_dir_all(parent).is_err() {
            return;
        }
    }
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&exclude) {
        let _ = file.write_all(marker.as_bytes());
    }
}
const HEADER: &str = "# 项目记忆\n\n智能体在历次会话中沉淀的项目约定与决策。可直接编辑本文件；每行一条。\n";
const MAX_BYTES: usize = 20 * 1024;
const MAX_ENTRIES: usize = 120;
const MAX_ENTRY_CHARS: usize = 1200;

/// 合法分类：写进条目前缀，便于人扫读。
pub fn is_valid_category(value: &str) -> bool {
    matches!(value, "convention" | "decision" | "bugfix" | "context")
}

fn memory_path(ws: &Workspace) -> AppResult<PathBuf> {
    ws.resolve(MEMORY_REL)
}

/// 读取记忆正文；文件不存在或过大时返回空串（不阻塞 Agent）。
pub fn read(ws: &Workspace) -> String {
    let Ok(path) = memory_path(ws) else {
        return String::new();
    };
    let Ok(bytes) = std::fs::read(&path) else {
        return String::new();
    };
    if bytes.len() > MAX_BYTES {
        return String::new();
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// 把记忆拆成条目（跳过标题与空行）。
pub fn entries(content: &str) -> Vec<String> {
    content
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("- "))
        .map(|line| line[2..].to_string())
        .collect()
}

/// 生成注入 system prompt 的片段。没有记忆时返回 None。
/// 保留旧签名供测试与后台调用；chat_send 用 `block_for` 做相关性筛选。
pub fn block(ws: &Workspace) -> Option<String> {
    block_for(ws, "")
}

/// 按当前任务文本筛选最相关的记忆，避免把 40 条陈年约定全量塞进每轮 system prompt。
/// 打分用简单的中文 bigram / 英文词匹配：命中越多、越靠后的条目分越高。
/// 无命中时兜底取最近 8 条，保证老记忆仍有被想起的机会。
pub fn block_for(ws: &Workspace, query: &str) -> Option<String> {
    let items = entries(&read(ws));
    if items.is_empty() {
        return None;
    }
    const MAX_INJECT: usize = 16;
    const FALLBACK_RECENT: usize = 8;

    let query_lower = query.to_ascii_lowercase();
    let mut scored: Vec<(i32, usize, &String)> = items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let lower = item.to_ascii_lowercase();
            let mut score = 0i32;
            // 英文/路径词：按空白与常见分隔符切分，长度 >= 2 才计分。
            for token in query_lower.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '/') {
                if token.chars().count() >= 2 && lower.contains(token) {
                    score += 3;
                }
            }
            // 中文 bigram：连续两个汉字命中即算相关，对中文任务更有效。
            let chars: Vec<char> = query_lower.chars().collect();
            for pair in chars.windows(2) {
                if !pair[0].is_whitespace() && pair[1].is_alphanumeric() {
                    let gram: String = pair.iter().collect();
                    if lower.contains(&gram) {
                        score += 1;
                    }
                }
            }
            (score, index, item)
        })
        .collect();

    scored.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
    let any_match = scored.first().is_some_and(|(score, _, _)| *score > 0);
    let take = if any_match { MAX_INJECT } else { FALLBACK_RECENT };
    let mut chosen: Vec<&String> = scored.into_iter().take(take).map(|(_, _, item)| item).collect();
    // 按原始时间顺序输出，避免相关度排序打乱因果。
    chosen.sort_by_key(|item| items.iter().position(|origin| origin == *item).unwrap_or(usize::MAX));

    let body = chosen.iter().map(|item| format!("- {item}")).collect::<Vec<_>>().join("\n");
    // 只读/规划权限下不引导模型调用 memory_write，避免诱导一次注定被后端拒绝的写入。
    let update_hint = if ws.permission.can_write() {
        "，并可调用 memory_write 更新记忆"
    } else {
        ""
    };
    Some(format!(
        "【项目记忆 · 跨会话上下文】以下是此前会话沉淀的约定与决策（已按当前任务相关性筛选），优先遵守；如与用户本次要求冲突，以本次要求为准{update_hint}：\n{body}\n"
    ))
}

fn normalize(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase()
}

fn timestamp() -> String {
    // 不引入额外时间格式化依赖：用本地时区偏移换算到分钟。
    let now_ms = fsutil::now_ms();
    let secs = now_ms / 1000;
    let days = secs.div_euclid(86_400);
    let day_secs = secs.rem_euclid(86_400);
    // Howard Hinnant 的 civil_from_days，UTC 日期足够用于记忆排序。
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        day_secs / 3600,
        (day_secs % 3600) / 60
    )
}

/// 追加一条记忆。内容相同（忽略空白与大小写）时不重复写入。
pub fn append(ws: &Workspace, category: &str, content: &str) -> AppResult<Value> {
    // 最终防线：任何调用路径（工具执行、命令、将来新增入口）都必须经过这里。
    // 只读/规划权限下不得写入项目记忆，与其他工作区写操作保持一致。
    if !ws.permission.can_write() {
        return Err(AppError::Config(
            "当前工作区为只读/规划权限，不能写入项目记忆".into(),
        ));
    }
    let text = content.trim();
    if text.is_empty() {
        return Err(AppError::Config("记忆内容不能为空".into()));
    }
    if text.chars().count() > MAX_ENTRY_CHARS {
        return Err(AppError::Config(format!(
            "单条记忆最多 {MAX_ENTRY_CHARS} 字，请精简后再写"
        )));
    }
    let category = if is_valid_category(category) {
        category
    } else {
        "context"
    };
    ensure_git_excluded(ws);
    // resolve 要求父目录已存在；先建 .foru 再解析，仍走沙箱校验。
    std::fs::create_dir_all(ws.root.join(".foru"))?;
    let path = memory_path(ws)?;
    let existing = read(ws);
    let needle = normalize(text);
    if entries(&existing)
        .iter()
        .any(|item| normalize(item).contains(&needle))
    {
        return Ok(json!({ "ok": true, "skipped": true, "reason": "已有相同记忆", "path": MEMORY_REL }));
    }

    let flat = text.replace(['\n', '\r', '\t'], " ");
    let line = format!("- [{}] [{}] {}", timestamp(), category, flat);
    // 正文优先保留最近的条目，老条目先丢弃，保证新记忆一定落盘。
    let mut kept = entries(&existing);
    if kept.len() >= MAX_ENTRIES {
        kept = kept.split_off(kept.len() - MAX_ENTRIES + 1);
    }
    kept.push(line);
    let body = kept
        .into_iter()
        .map(|item| format!("- {item}"))
        .collect::<Vec<_>>()
        .join("\n");
    let output = format!("{HEADER}{body}\n");
    if output.len() > MAX_BYTES {
        return Err(AppError::Config("项目记忆已达到体积上限，请先清理 .foru/MEMORY.md".into()));
    }

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("md.tmp");
    std::fs::write(&tmp, output)?;
    std::fs::rename(&tmp, &path)?;
    Ok(json!({ "ok": true, "skipped": false, "path": MEMORY_REL }))
}

/// 用户手动编辑整份记忆（前端面板用）。保留沙箱与体积上限。
pub fn set_content(ws: &Workspace, content: &str) -> AppResult<Value> {
    if content.len() > MAX_BYTES {
        return Err(AppError::Config(format!("项目记忆最多 {MAX_BYTES} 字节")));
    }
    ensure_git_excluded(ws);
    std::fs::create_dir_all(ws.root.join(".foru"))?;
    let path = memory_path(ws)?;
    let tmp = path.with_extension("md.tmp");
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, &path)?;
    Ok(json!({ "ok": true, "path": MEMORY_REL, "bytes": content.len() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace(root: PathBuf) -> Workspace {
        Workspace {
            root,
            permission: crate::infra::workspace::AgentPermission::Full,
            max_files: 100,
            max_read_bytes: 1024 * 1024,
            max_shell_secs: 10,
            extra_excludes: String::new(),
            backup_dir: PathBuf::new(),
        }
    }

    #[test]
    fn append_creates_file_dedupes_and_builds_prompt_block() {
        let root = std::env::temp_dir().join(format!(
            "foru-memory-{}-{}",
            std::process::id(),
            fsutil::now_ms()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let ws = workspace(root.clone());
        assert!(block(&ws).is_none());

        let first = append(&ws, "decision", "鉴权统一走本地 token").unwrap();
        assert_eq!(first["skipped"], false);
        let second = append(&ws, "decision", "鉴权统一走本地 token").unwrap();
        assert_eq!(second["skipped"], true);

        append(&ws, "bugfix", "不要在 release 里开 strip").unwrap();
        let content = read(&ws);
        assert_eq!(entries(&content).len(), 2);
        assert!(content.contains("[decision] 鉴权统一走本地 token"));
        let block = block(&ws).unwrap();
        assert!(block.contains("项目记忆"));
        assert!(block.contains("不要在 release 里开 strip"));

        set_content(&ws, HEADER).unwrap();
        assert!(entries(&read(&ws)).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn append_rejects_read_only_permission_and_hides_hint() {
        let root = std::env::temp_dir().join(format!("foru-mem-ro-{}", fsutil::now_ms()));
        std::fs::create_dir_all(&root).unwrap();
        let mut ws = workspace(root.clone());
        for permission in [
            crate::infra::workspace::AgentPermission::Read,
            crate::infra::workspace::AgentPermission::Plan,
        ] {
            ws.permission = permission;
            assert!(append(&ws, "decision", "只读测试").is_err(), "{permission:?} 不应写入");
        }
        assert!(!root.join(".foru").join("MEMORY.md").exists());

        // 只读档注入的记忆文案不再引导模型调用 memory_write。
        ws.permission = crate::infra::workspace::AgentPermission::Read;
        append(&workspace(root.clone()), "context", "一条既有记忆").unwrap();
        let injected = block(&ws).unwrap();
        assert!(!injected.contains("memory_write"), "{injected}");
        ws.permission = crate::infra::workspace::AgentPermission::Full;
        assert!(block(&ws).unwrap().contains("memory_write"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn memory_dir_is_git_excluded_idempotently() {
        let root = std::env::temp_dir().join(format!("foru-mem-git-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join(".git").join("info")).unwrap();
        let ws = workspace(root.clone());

        ensure_git_excluded(&ws);
        let exclude = root.join(".git").join("info").join("exclude");
        let first = std::fs::read_to_string(&exclude).unwrap();
        assert!(first.contains(".foru/"));

        ensure_git_excluded(&ws);
        ensure_git_excluded(&ws);
        let second = std::fs::read_to_string(&exclude).unwrap();
        assert_eq!(first, second, "重复调用不得重复追加排除规则");

        let _ = std::fs::remove_dir_all(&root);
    }
}
