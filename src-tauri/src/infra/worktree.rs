//! git worktree 级任务隔离。
//!
//! 目标：让同一个仓库上的多个 Agent 任务互不踩踏。每个任务拿到独立的
//! 工作目录与分支，确认后再合并回主线。所有 worktree 都放在应用数据目录，
//! 不在用户项目里生成额外文件夹，也不会被项目自己的扫描器当成源码。

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::error::{AppError, AppResult};

const MANAGED_DIR: &str = "worktrees";
const BRANCH_PREFIX: &str = "foru/";
const MAX_NAME: usize = 40;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeInfo {
    pub name: String,
    pub path: String,
    pub branch: String,
    pub head: String,
    pub active: bool,
    pub managed: bool,
    pub dirty: bool,
    pub status: String,
    pub locked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeOutcome {
    pub ok: bool,
    pub message: String,
    #[serde(default)]
    pub output: String,
    #[serde(default)]
    pub worktree: Option<WorktreeInfo>,
}

pub fn valid_name(name: &str) -> bool {
    let name = name.trim();
    !name.is_empty()
        && name.len() <= MAX_NAME
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn canonical(path: &Path) -> AppResult<PathBuf> {
    path.canonicalize()
        .map_err(|e| AppError::Config(format!("路径无法访问：{}：{e}", path.display())))
}

fn git_output(root: &Path, args: &[&str]) -> AppResult<std::process::Output> {
    Command::new("git")
        .args(args)
        .current_dir(root)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| AppError::Config(format!("无法执行 git：{e}。请确认已安装 git")))
}

fn git_text(root: &Path, args: &[&str]) -> AppResult<String> {
    let output = git_output(root, args)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(AppError::Config(if stderr.is_empty() {
            format!("git {} 失败", args.join(" "))
        } else {
            stderr
        }));
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

fn is_repo(root: &Path) -> bool {
    git_text(root, &["rev-parse", "--is-inside-work-tree"])
        .map(|text| text.trim() == "true")
        .unwrap_or(false)
}

fn repo_root(root: &Path) -> AppResult<PathBuf> {
    let text = git_text(root, &["rev-parse", "--show-toplevel"])?;
    canonical(&PathBuf::from(text.trim()))
}

fn repo_key(root: &Path) -> String {
    let digest = Sha256::digest(root.to_string_lossy().as_bytes());
    hex::encode(digest)[..16].to_string()
}

pub fn managed_root(data_dir: &Path, repo: &Path) -> AppResult<PathBuf> {
    let root = repo_root(repo)?;
    Ok(data_dir.join(MANAGED_DIR).join(repo_key(&root)))
}

fn worktree_path(data_dir: &Path, repo: &Path, name: &str) -> AppResult<PathBuf> {
    if !valid_name(name) {
        return Err(AppError::Config(
            "任务名只能包含字母、数字、下划线、短横线，且不超过 40 字符".into(),
        ));
    }
    Ok(managed_root(data_dir, repo)?.join(name))
}

/// 解析会话的实际工作目录：若会话切换到了某个隔离 worktree，就用它替换原工作区。
/// 只允许切换到本应用管理、且确实属于该仓库的 worktree，绝不相信前端传来的绝对路径。
pub fn resolve_workspace_root(configured: &Path, active: &str, data_dir: &Path) -> AppResult<PathBuf> {
    let active = active.trim();
    if active.is_empty() {
        return Ok(configured.to_path_buf());
    }
    if !configured.is_dir() {
        return Err(AppError::Config("原工作区已不存在，无法使用任务隔离目录".into()));
    }
    let expected = repo_root(configured)?;
    let list = list(configured, data_dir)?;
    let found = list
        .into_iter()
        .find(|item| item.name == active && item.managed)
        .ok_or_else(|| AppError::Config(format!("任务隔离目录「{active}」不存在或已被删除")))?;
    let path = canonical(Path::new(&found.path))?;
    if repo_root(&path)? != expected {
        return Err(AppError::Config("该隔离目录不属于当前项目仓库".into()));
    }
    Ok(path)
}

fn branch_name(name: &str) -> String {
    format!("{BRANCH_PREFIX}{name}")
}

/// 解析 `git worktree list --porcelain` 输出。
fn parse_list(text: &str, managed: &Path, active_path: Option<&Path>) -> Vec<WorktreeInfo> {
    let mut out = Vec::new();
    let mut current: Option<WorktreeInfo> = None;
    let finish = |item: &mut Option<WorktreeInfo>, out: &mut Vec<WorktreeInfo>| {
        if let Some(item) = item.take() {
            if !item.path.is_empty() {
                out.push(item);
            }
        }
    };
    for line in text.lines() {
        if line.is_empty() {
            finish(&mut current, &mut out);
            continue;
        }
        let Some((key, value)) = line.split_once(' ') else { continue };
        if current.is_none() {
            current = Some(WorktreeInfo {
                name: String::new(),
                path: String::new(),
                branch: String::new(),
                head: String::new(),
                active: false,
                managed: false,
                dirty: false,
                status: "clean".into(),
                locked: false,
            });
        }
        let item = current.as_mut().unwrap();
        match key {
            "worktree" => item.path = value.to_string(),
            "HEAD" => item.head = value.chars().take(12).collect(),
            "branch" => {
                item.branch = value
                    .strip_prefix("refs/heads/")
                    .unwrap_or(value)
                    .to_string()
            }
            "detached" => item.branch = "detached".into(),
            "bare" => item.branch = "bare".into(),
            "locked" => item.locked = true,
            "prunable" => item.status = "prunable".into(),
            _ => {}
        }
    }
    finish(&mut current, &mut out);
    let managed = canonical_or(managed);
    let active = active_path.map(|path| canonical_or(path));
    for item in &mut out {
        let path = PathBuf::from(&item.path);
        let real = canonical_or(&path);
        item.path = real.to_string_lossy().to_string();
        item.managed = real.starts_with(&managed);
        item.active = active.as_ref().map(|value| value == &real).unwrap_or(false);
        if item.managed && item.status == "clean" {
            let name = path
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or("");
            item.name = name.to_string();
            let output = git_output(&path, &["status", "--porcelain"]);
            match output {
                Ok(output) if output.status.success() => {
                    let changes = String::from_utf8_lossy(&output.stdout)
                        .lines()
                        .filter(|line| !line.trim().is_empty())
                        .count();
                    item.dirty = changes > 0;
                    item.status = if changes > 0 {
                        format!("{changes} 个未提交改动")
                    } else {
                        "clean".into()
                    };
                }
                Ok(output) => {
                    item.status = String::from_utf8_lossy(&output.stderr)
                        .trim()
                        .chars()
                        .take(120)
                        .collect();
                }
                Err(error) => item.status = error.message(),
            }
        } else if item.status == "clean" {
            item.name = path
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or("")
                .to_string();
        }
    }
    out
}

fn canonical_or(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

pub fn list(repo: &Path, data_dir: &Path) -> AppResult<Vec<WorktreeInfo>> {
    if !repo.is_dir() {
        return Err(AppError::Config("请先选择工作区文件夹".into()));
    }
    if !is_repo(repo) {
        return Ok(Vec::new());
    }
    let text = git_text(repo, &["worktree", "list", "--porcelain"])?;
    let managed = managed_root(data_dir, repo)?;
    Ok(parse_list(&text, &managed, None))
}

pub fn create(
    repo: &Path,
    data_dir: &Path,
    name: &str,
    base: &str,
) -> AppResult<WorktreeOutcome> {
    if !valid_name(name) {
        return Err(AppError::Config(
            "任务名只能包含字母、数字、下划线、短横线，且不超过 40 字符".into(),
        ));
    }
    if !is_repo(repo) {
        return Err(AppError::Config("当前工作区不是 Git 仓库，无法创建隔离目录".into()));
    }
    let root = repo_root(repo)?;
    let base = base.trim();
    if base.contains(' ') || base.contains("..") || base.starts_with('-') {
        return Err(AppError::Config("基线分支/提交名不合法".into()));
    }
    let base = if base.is_empty() { "HEAD" } else { base };
    let path = worktree_path(data_dir, repo, name)?;
    if path.exists() {
        return Err(AppError::Config(format!("任务目录「{name}」已存在，请换一个名字")));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| AppError::Io(format!("创建 worktree 父目录失败：{e}")))?;
    }
    let branch = branch_name(name);
    let output = git_output(
        &root,
        &[
            "worktree",
            "add",
            "-b",
            &branch,
            &path.to_string_lossy(),
            base,
        ],
    )?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(AppError::Config(if detail.is_empty() {
            "创建隔离目录失败，可能是分支已存在或基线不存在".into()
        } else {
            detail
        }));
    }
    let message = format!("已创建隔离目录 {name}（分支 {branch}，基线 {base}）");
    Ok(WorktreeOutcome {
        ok: true,
        message: message.clone(),
        output: String::from_utf8_lossy(&output.stdout).to_string(),
        worktree: Some(WorktreeInfo {
            name: name.to_string(),
            path: path.to_string_lossy().to_string(),
            branch,
            head: String::new(),
            active: false,
            managed: true,
            dirty: false,
            status: "clean".into(),
            locked: false,
        }),
    })
}

fn find_worktree(repo: &Path, data_dir: &Path, name: &str) -> AppResult<WorktreeInfo> {
    list(repo, data_dir)?
        .into_iter()
        .find(|item| item.name == name && item.managed)
        .ok_or_else(|| AppError::Config(format!("找不到隔离目录「{name}」")))
}

pub fn status(repo: &Path, data_dir: &Path, name: Option<&str>) -> AppResult<Value> {
    if !is_repo(repo) {
        return Ok(json!({ "isRepo": false, "worktrees": [] }));
    }
    let items = list(repo, data_dir)?;
    let filtered: Vec<WorktreeInfo> = match name {
        Some(name) => items
            .into_iter()
            .filter(|item| &item.name == name)
            .collect(),
        None => items,
    };
    Ok(json!({ "isRepo": true, "worktrees": filtered }))
}

pub fn diff(repo: &Path, data_dir: &Path, name: &str) -> AppResult<WorktreeOutcome> {
    let root = repo_root(repo)?;
    let item = find_worktree(repo, data_dir, name)?;
    let branch = if item.branch.is_empty() || item.branch == "detached" {
        return Err(AppError::Config("该隔离目录没有可对比的分支".into()));
    } else {
        item.branch.clone()
    };
    let base = git_text(&root, &["merge-base", "HEAD", &branch])?;
    let text = git_text(&root, &["diff", "--stat", base.trim(), &branch])?;
    Ok(WorktreeOutcome {
        ok: true,
        message: format!("隔离目录 {name} 相对主线的改动"),
        output: text,
        worktree: Some(item),
    })
}

pub fn merge(
    repo: &Path,
    data_dir: &Path,
    name: &str,
    delete_branch: bool,
) -> AppResult<WorktreeOutcome> {
    let root = repo_root(repo)?;
    let item = find_worktree(repo, data_dir, name)?;
    if item.dirty {
        return Err(AppError::Config(
            "隔离目录还有未提交改动，请先在里面提交后再合并".into(),
        ));
    }
    if item.branch.is_empty() || item.branch == "detached" {
        return Err(AppError::Config("该隔离目录没有可合并的分支".into()));
    }
    let output = git_output(&root, &["merge", "--no-edit", &item.branch])?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        return Err(AppError::Config(format!(
            "合并失败（可能有冲突，主线工作区未清理）：{}\n{}",
            stdout, stderr
        )));
    }
    if delete_branch {
        let _ = git_output(&root, &["branch", "-d", &item.branch]);
    }
    Ok(WorktreeOutcome {
        ok: true,
        message: format!("已将 {}（{}）合并到主线", item.name, item.branch),
        output: String::from_utf8_lossy(&output.stdout).to_string(),
        worktree: Some(item),
    })
}

pub fn remove(
    repo: &Path,
    data_dir: &Path,
    name: &str,
    delete_branch: bool,
) -> AppResult<WorktreeOutcome> {
    let root = repo_root(repo)?;
    let item = find_worktree(repo, data_dir, name)?;
    let path = PathBuf::from(&item.path);
    if item.dirty {
        return Err(AppError::Config(
            "隔离目录还有未提交改动，为避免丢失请先提交，或手动运行 git worktree remove --force".into(),
        ));
    }
    let output = git_output(
        &root,
        &["worktree", "remove", &path.to_string_lossy()],
    )?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(AppError::Config(detail));
    }
    if delete_branch && !item.branch.is_empty() && item.branch != "detached" {
        let _ = git_output(&root, &["branch", "-d", &item.branch]);
    }
    Ok(WorktreeOutcome {
        ok: true,
        message: format!("已删除隔离目录 {name}"),
        output: String::new(),
        worktree: None,
    })
}

/// 供工具白名单判断：工作区是否位于 Git 仓库中。
pub fn is_git_repo(path: &Path) -> bool {
    path.is_dir() && is_repo(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn unique_names(items: &[String]) -> Vec<String> {
        let mut seen = HashSet::new();
        items
            .iter()
            .filter(|name| seen.insert((*name).clone()))
            .cloned()
            .collect()
    }

    #[test]
    fn validates_worktree_names() {
        assert!(valid_name("task-1"));
        assert!(valid_name("task_2"));
        assert!(!valid_name("../escape"));
        assert!(!valid_name("has space"));
        assert!(!valid_name(""));
        assert!(!valid_name(&"a".repeat(41)));
    }

    #[test]
    fn parses_porcelain_output() {
        let text = "worktree /tmp/main\nHEAD abc1234567890\nbranch refs/heads/main\n\nworktree /tmp/foru/task-a\nHEAD def1234567890\nbranch refs/heads/foru/task-a\n";
        let items = parse_list(text, Path::new("/tmp/foru"), None);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].branch, "main");
        assert_eq!(items[1].name, "task-a");
    }

    #[test]
    fn dedupes_names() {
        assert_eq!(
            unique_names(&["a".into(), "b".into(), "a".into()]),
            vec!["a".to_string(), "b".to_string()]
        );
    }

    #[test]
    fn creates_switches_merges_and_removes_real_worktree() {
        let base = std::env::temp_dir().join(format!("foru_wt_test_{}", uuid::Uuid::new_v4()));
        let repo = base.join("repo");
        let data = base.join("data");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        let git = |args: &[&str], dir: &Path| {
            let status = Command::new("git")
                .args(args)
                .current_dir(dir)
                .stdin(std::process::Stdio::null())
                .output()
                .unwrap();
            assert!(
                status.status.success(),
                "git {} 失败：{}",
                args.join(" "),
                String::from_utf8_lossy(&status.stderr)
            );
        };
        git(&["init", "-q"], &repo);
        git(&["config", "user.email", "test@foru.local"], &repo);
        git(&["config", "user.name", "ForU Test"], &repo);
        std::fs::write(repo.join("README.md"), "initial\n").unwrap();
        git(&["add", "-A"], &repo);
        git(&["commit", "-q", "-m", "initial"], &repo);

        let created = create(&repo, &data, "task-a", "HEAD").unwrap();
        assert!(created.ok);
        let path = PathBuf::from(created.worktree.unwrap().path);
        assert!(path.is_dir());

        let items = list(&repo, &data).unwrap();
        let managed: Vec<&WorktreeInfo> = items.iter().filter(|item| item.managed).collect();
        assert_eq!(managed.len(), 1);
        assert_eq!(managed[0].name, "task-a");

        std::fs::write(path.join("feature.txt"), "from isolated task\n").unwrap();
        git(&["add", "-A"], &path);
        git(&["commit", "-q", "-m", "feature"], &path);
        let merged = merge(&repo, &data, "task-a", false).unwrap();
        assert!(merged.ok);
        assert!(repo.join("feature.txt").is_file());

        let removed = remove(&repo, &data, "task-a", true).unwrap();
        assert!(removed.ok);
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&base);
    }
}
