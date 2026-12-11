//! 覆盖保护：写入前校验目标，避免静默覆盖用户已有文件。

use std::path::{Path, PathBuf};

use crate::error::{AppError, AppResult};

/// 只允许写入给定根目录之下（防路径穿越）。
#[allow(dead_code)]
pub fn ensure_within(root: &Path, target: &Path) -> AppResult<PathBuf> {
    let root = root
        .canonicalize()
        .map_err(|e| AppError::Io(format!("无法解析目录 {}: {e}", root.display())))?;
    let parent = target
        .parent()
        .ok_or_else(|| AppError::Config("目标路径缺少父目录".into()))?;
    std::fs::create_dir_all(parent)?;
    let parent = parent
        .canonicalize()
        .map_err(|e| AppError::Io(format!("无法解析目录 {}: {e}", parent.display())))?;
    if !parent.starts_with(&root) {
        return Err(AppError::Config(format!(
            "目标路径越界: {}",
            target.display()
        )));
    }
    Ok(target.to_path_buf())
}

/// 若目标存在且不是本应用管理的模型文件，则拒绝覆盖。
#[allow(dead_code)]
pub fn refuse_overwrite(path: &Path) -> AppResult<()> {
    if path.exists() {
        return Err(AppError::Config(format!(
            "目标文件已存在，请先删除或改用导入：{}",
            path.display()
        )));
    }
    Ok(())
}
