//! CLI 命令：检测/安装 `foru` 命令行工具到用户 PATH。
//!
//! 桌面端与 CLI 共用同一个 `foru` 二进制（Cargo 的两个 bin target）。
//! GUI 运行时，`foru` 二进制与当前 app 同目录：
//!   - dev:     ~/.foru/build-target/debug/foru（与 debug/app 同目录）
//!   - 打包版:  ForU.app/Contents/MacOS/foru（与 app 同目录）
//! 安装方式是在 `~/.local/bin/foru` 建立指向该二进制的符号链接。
//! `~/.local/bin` 是 macOS/Linux 常见的用户级 bin 目录，用户通常已将其加入 PATH。

use serde::Serialize;

use crate::cli::agents;
use crate::error::{AppError, AppResult};

const LINK_NAME: &str = if cfg!(windows) { "foru.exe" } else { "foru" };

fn path_dir() -> AppResult<std::path::PathBuf> {
    let home = dirs::home_dir()
        .ok_or_else(|| AppError::Config("无法定位用户主目录".into()))?;
    Ok(home.join(".local").join("bin"))
}

/// 候选源二进制：当前 exe 同目录优先，其次 dev target（兜底）。
fn source_candidates() -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            out.push(dir.join(LINK_NAME));
        }
    }
    // dev 模式兜底：与 CARGO_TARGET_DIR=~/.foru/build-target 约定一致。
    if let Some(home) = dirs::home_dir() {
        out.push(home.join(".foru").join("build-target").join("debug").join(LINK_NAME));
    }
    out
}

fn find_source() -> Option<std::path::PathBuf> {
    source_candidates()
        .into_iter()
        .find(|p| p.is_file())
        .map(|p| {
            std::fs::canonicalize(&p).unwrap_or(p)
        })
}

/// 链接/文件是否指向一个仍然有效的二进制。
/// is_file() 会跟随符号链接，断链返回 false；也兼容 Windows 的文件复制。
fn link_is_valid(link: &std::path::Path) -> bool {
    link.is_file()
}

/// 判断安装目录是否"在 PATH 中"。
/// GUI 从 Finder 启动时进程 PATH 不含用户的 shell 配置，因此同时检查
/// 常见 shell 启动文件里是否导出了该目录，避免界面误报"不在 PATH"。
fn in_user_path(dir: &std::path::Path) -> bool {
    let dir_canon = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let in_process = std::env::var_os("PATH")
        .map(|paths| {
            std::env::split_paths(&paths).any(|p| {
                std::fs::canonicalize(&p).unwrap_or(p.clone()) == dir_canon
            })
        })
        .unwrap_or(false);
    if in_process {
        return true;
    }

    let dir_str = dir.to_string_lossy();
    let home = match dirs::home_dir() {
        Some(h) => h,
        None => return false,
    };
    // 只要任一 shell 配置文件里出现该目录路径，即认为用户已配置 PATH。
    for name in [".zshrc", ".zprofile", ".zshenv", ".bashrc", ".bash_profile", ".profile"] {
        let file = home.join(name);
        if let Ok(content) = std::fs::read_to_string(&file) {
            if content.contains(dir_str.as_ref()) || content.contains("$HOME/.local/bin") || content.contains("~/.local/bin") {
                return true;
            }
        }
    }
    false
}

fn build_status() -> AppResult<CliInstallStatus> {
    let dir = path_dir()?;
    let link = dir.join(LINK_NAME);
    let in_path = in_user_path(&dir);
    let installed = link_is_valid(&link);
    let source = find_source();
    let source_path = source
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let link_path = link.to_string_lossy().into_owned();
    let path_dir = dir.to_string_lossy().into_owned();

    let message = if installed && in_path {
        "foru 命令已就绪，可直接在终端运行 `foru serve` / `foru launch`。".into()
    } else if installed && !in_path {
        format!(
            "foru 已安装，但 {path_dir} 不在 PATH 中。请在 shell 配置里添加：export PATH=\"{path_dir}:$PATH\""
        )
    } else if source.is_none() {
        "未找到 foru 二进制。请先执行 `pnpm tauri dev` 或打包应用，再点击安装。".into()
    } else {
        format!(
            "检测到 foru 二进制，点击「一键安装」即可创建 {link_path} 链接。"
        )
    };

    Ok(CliInstallStatus {
        installed,
        link_path,
        source_path,
        in_path,
        path_dir,
        needs_rehash: installed && in_path,
        source_available: source.is_some(),
        message,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CliInstallStatus {
    /// ~/.local/bin/foru 是否已链接到有效二进制
    pub installed: bool,
    /// 链接路径
    pub link_path: String,
    /// 源二进制路径（空表示未找到）
    pub source_path: String,
    /// ~/.local/bin 是否已在 PATH
    pub in_path: bool,
    /// 安装目录绝对路径
    pub path_dir: String,
    /// 安装后是否需要 rehash / 重开终端
    pub needs_rehash: bool,
    /// 是否检测到可安装的源二进制
    pub source_available: bool,
    /// 面向用户的提示
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CliAgentInfo {
    pub key: String,
    pub display: String,
    pub binary: String,
    /// 接入协议：chat / responses / anthropic / gemini
    pub transport: String,
    pub run_hint: String,
}

/// 查询 CLI 安装状态。
#[tauri::command]
pub fn cli_status() -> AppResult<CliInstallStatus> {
    build_status()
}

/// 把 source 安装为 dir 下的 foru 链接。抽出以便用临时目录测试。
fn install_link(source: &std::path::Path, dir: &std::path::Path) -> AppResult<std::path::PathBuf> {
    let link = dir.join(LINK_NAME);
    std::fs::create_dir_all(dir)
        .map_err(|e| AppError::Io(format!("创建安装目录失败: {e}")))?;

    // 幂等：已存在则移除旧的链接/文件。
    if link.exists() || link.symlink_metadata().is_ok() {
        if link.is_dir() && std::fs::read_link(&link).is_err() {
            return Err(AppError::Config(format!(
                "{} 是一个已存在的目录，无法创建链接，请手动处理。",
                link.display()
            )));
        }
        std::fs::remove_file(&link)
            .map_err(|e| AppError::Io(format!("移除旧链接失败: {e}")))?;
    }

    #[cfg(unix)]
    std::os::unix::fs::symlink(source, &link)
        .map_err(|e| AppError::Io(format!("创建符号链接失败: {e}")))?;
    #[cfg(windows)]
    std::fs::copy(source, &link)
        .map_err(|e| AppError::Io(format!("复制 CLI 二进制失败: {e}")))?;

    Ok(link)
}

/// 一键安装：把 foru 二进制软链到 ~/.local/bin。
#[tauri::command]
pub fn cli_install() -> AppResult<CliInstallStatus> {
    let dir = path_dir()?;
    let source = find_source()
        .ok_or_else(|| AppError::Config(
            "未找到 foru 二进制。请先运行 `pnpm tauri dev` 或执行打包，再重试安装。".into()
        ))?;
    install_link(&source, &dir)?;
    build_status()
}

/// 受支持的 Agent 列表（供设置界面展示，避免前后端清单漂移）。
#[tauri::command]
pub fn cli_agents() -> AppResult<Vec<CliAgentInfo>> {
    Ok(agents::AGENTS
        .iter()
        .map(|a| CliAgentInfo {
            key: a.key.to_string(),
            display: a.display.to_string(),
            binary: a.binary.to_string(),
            transport: match a.transport {
                agents::Transport::OpenAiChat => "chat".into(),
                agents::Transport::OpenAiResponses => "responses".into(),
                agents::Transport::AnthropicMessages => "anthropic".into(),
                agents::Transport::Gemini => "gemini".into(),
            },
            run_hint: a.run_hint.to_string(),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("foru-cli-test-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn install_link_creates_valid_symlink() {
        let dir = temp_dir("install");
        let source = dir.join("source-foru");
        std::fs::write(&source, b"#!/bin/sh\necho foru").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let link = install_link(&source, &dir).unwrap();
        assert!(link_is_valid(&link), "链接应指向有效二进制");
        #[cfg(unix)]
        assert_eq!(std::fs::read_link(&link).unwrap(), source);

        // 幂等：再次安装不应失败。
        let link2 = install_link(&source, &dir).unwrap();
        assert_eq!(link2, link);
        assert!(link_is_valid(&link2));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn install_link_replaces_broken_link() {
        let dir = temp_dir("broken");
        let missing = dir.join("gone");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&missing, dir.join(LINK_NAME)).unwrap();
        assert!(!link_is_valid(&dir.join(LINK_NAME)), "断链应判定为无效");

        let real = dir.join("real-foru");
        std::fs::write(&real, b"binary").unwrap();
        let link = install_link(&real, &dir).unwrap();
        assert!(link_is_valid(&link), "重新安装后应有效");

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn install_link_rejects_real_directory() {
        let dir = temp_dir("dircase");
        let occupied = dir.join(LINK_NAME);
        std::fs::create_dir_all(&occupied).unwrap();
        let source = dir.join("foru-src");
        std::fs::write(&source, b"x").unwrap();
        assert!(install_link(&source, &dir).is_err(), "目标是真实目录时应报错");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
