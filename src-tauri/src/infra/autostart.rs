//! 开机自启：原生实现，不引入额外插件依赖（纯本地、无联网）。
//!
//! - macOS：在 ~/Library/LaunchAgents 写入/删除 LaunchAgent plist。
//! - Windows：写入注册表 HKCU\Software\Microsoft\Windows\CurrentVersion\Run（经 reg.exe）。
//! - Linux：在 ~/.config/autostart 写入/删除 .desktop 文件。
//! - 开发模式（非打包应用）：拒绝设置，避免把裸二进制注册为自启项。

use std::path::PathBuf;

use crate::error::{AppError, AppResult};

const LABEL: &str = "com.foru.desktop.autostart";
const LEGACY_LABEL: &str = "com.localllm.desktop.autostart";
#[allow(dead_code)]
const APP_DISPLAY_NAME: &str = "ForU";

/// 当前可执行文件是打包后的应用吗？（macOS 打包后路径含 Contents/MacOS/）
fn bundled_executable() -> AppResult<PathBuf> {
    let exe = std::env::current_exe()?;
    #[cfg(target_os = "macos")]
    {
        let s = exe.to_string_lossy();
        if !s.contains(".app/Contents/MacOS/") {
            return Err(AppError::Config(
                "开发调试模式不支持设置开机自启，请使用打包后的应用".into(),
            ));
        }
    }
    Ok(exe)
}

fn agents_dir() -> AppResult<PathBuf> {
    let home = std::env::var("HOME")
        .map_err(|_| AppError::Config("无法读取用户主目录".into()))?;
    Ok(PathBuf::from(home).join("Library/LaunchAgents"))
}

fn plist_path() -> AppResult<PathBuf> {
    Ok(agents_dir()?.join(format!("{LABEL}.plist")))
}

/// 清理旧版本（com.localllm.desktop）残留的自启项，避免改名后重复启动。
fn remove_legacy_entry() {
    #[cfg(target_os = "macos")]
    {
        if let Ok(dir) = agents_dir() {
            let old = dir.join(format!("{LEGACY_LABEL}.plist"));
            if old.exists() {
                let _ = std::process::Command::new("launchctl")
                    .args(["unload", "-w"])
                    .arg(&old)
                    .output();
                let _ = std::fs::remove_file(&old);
            }
        }
    }
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("reg")
            .args([
                "delete",
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                "/v",
                "LocalLLMDesktop",
                "/f",
            ])
            .output();
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        if let Ok(home) = std::env::var("HOME") {
            let old = PathBuf::from(home)
                .join(".config/autostart")
                .join("com.localllm.desktop.desktop");
            if old.exists() {
                let _ = std::fs::remove_file(old);
            }
        }
    }
}

pub fn is_enabled() -> AppResult<bool> {
    #[cfg(target_os = "macos")]
    {
        // 兼容：旧 label 仍存在时视为已启用，并顺手清理旧项（下次切换会写新 label）。
        let legacy_exists = agents_dir()
            .map(|d| d.join(format!("{LEGACY_LABEL}.plist")).exists())
            .unwrap_or(false);
        Ok(plist_path()?.exists() || legacy_exists)
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(false)
    }
}

pub fn set_enabled(enabled: bool) -> AppResult<bool> {
    // 无论开关，先清掉旧版本自启残留，避免两份自启项并存。
    remove_legacy_entry();
    #[cfg(target_os = "macos")]
    {
        let path = plist_path()?;
        if enabled {
            let exe = bundled_executable()?;
            std::fs::create_dir_all(agents_dir()?)?;
            let xml = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{exe}</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <false/>
</dict>
</plist>
"#,
                exe = exe.to_string_lossy()
            );
            std::fs::write(&path, xml)?;
            // 立即加载；若加载失败（如路径含空格转义问题）仍保留 plist，下次登录生效。
            let _ = std::process::Command::new("launchctl")
                .args(["load", "-w"])
                .arg(&path)
                .output();
        } else {
            if path.exists() {
                let _ = std::process::Command::new("launchctl")
                    .args(["unload", "-w"])
                    .arg(&path)
                    .output();
                std::fs::remove_file(&path)?;
            }
        }
        Ok(enabled)
    }
    #[cfg(target_os = "windows")]
    {
        let exe = bundled_executable()?;
        let status = std::process::Command::new("reg")
            .args([
                "add",
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                "/v",
                APP_DISPLAY_NAME,
                "/t",
                "REG_SZ",
                "/d",
                &exe.to_string_lossy(),
                "/f",
            ])
            .status()?;
        if !status.success() {
            return Err(AppError::Config("写入开机自启注册表失败".into()));
        }
        Ok(enabled)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        // Linux：XDG autostart .desktop
        let home = std::env::var("HOME")
            .map_err(|_| AppError::Config("无法读取用户主目录".into()))?;
        let dir = PathBuf::from(home).join(".config/autostart");
        let path = dir.join("com.foru.desktop.desktop");
        if enabled {
            let exe = bundled_executable()?;
            std::fs::create_dir_all(&dir)?;
            let content = format!(
                "[Desktop Entry]\nType=Application\nName=ForU\nExec={}\nX-GNOME-Autostart-enabled=true\n",
                exe.to_string_lossy()
            );
            std::fs::write(path, content)?;
        } else if path.exists() {
            std::fs::remove_file(path)?;
        }
        Ok(enabled)
    }
}
