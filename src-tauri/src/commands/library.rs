//! 资料库：把常用文档在应用数据目录里存一份，跨会话复用。
//!
//! 与会话附件的区别：
//! - 会话附件绑定某个会话（会话删除即消失），只能从本地路径导入一次；
//! - 资料库条目独立存在，导入时复制一份到应用数据目录，原文件删掉也不影响，
//!   只有在「引用」到某个会话时，才把副本索引进那个会话。
//!
//! 这样「常用资料」不用每次会话都重新翻硬盘，也让「+」菜单里的资料库
//! 真的能用——而不是摆一个点开是空的入口。

use std::path::{Path, PathBuf};

use tauri::State;

use crate::error::{AppError, AppResult};
use crate::infra::attachment;
use crate::infra::db;
use crate::infra::db::Db;
use crate::infra::fsutil::now_ms;
use crate::infra::store;
use crate::state::AppState;
use crate::types::{AttachmentRecord, LibraryItem};

/// 单个文件超过这个大小就不入库：资料库要长期留存，不适合塞大文件。
const MAX_LIBRARY_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// 一次导入最多处理的文件数，避免误选一个大目录把进程拖死。
const MAX_LIBRARY_FILES: usize = 50;
/// 目录扫描深度上限（与附件导入一致）。
const MAX_LIBRARY_DEPTH: usize = 3;

/// 列出资料库条目。
#[tauri::command]
pub async fn library_list(state: State<'_, AppState>) -> AppResult<Vec<LibraryItem>> {
    let db = state.db.clone();
    db::call(&db, move |conn| store::list_library_items(conn)).await
}

/// 导入文件或文件夹到资料库：复制副本到应用数据目录并登记元数据。
///
/// 同一个源路径只入一次库，重复导入会直接返回已有条目，不会产生第二份副本。
#[tauri::command]
pub async fn library_import(
    state: State<'_, AppState>,
    paths: Vec<String>,
) -> AppResult<Vec<LibraryItem>> {
    let db = state.db.clone();
    let data_dir = state.paths.data_dir.clone();
    import_paths(&db, &data_dir, &paths).await
}

/// 导入的核心逻辑（与 Tauri 状态解耦，便于单测覆盖文件复制与去重）。
async fn import_paths(db: &Db, data_dir: &Path, paths: &[String]) -> AppResult<Vec<LibraryItem>> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let mut files: Vec<PathBuf> = Vec::new();
    for raw in paths {
        let path = PathBuf::from(raw);
        if path.is_dir() {
            collect_files(&path, &mut files, 0);
        } else if path.is_file() {
            files.push(path);
        }
    }
    files.truncate(MAX_LIBRARY_FILES);

    let existing = db::call(db, move |conn| store::list_library_items(conn)).await?;
    let known: Vec<String> = existing.iter().map(|item| item.source.clone()).collect();

    let lib_dir = data_dir.join("library");
    std::fs::create_dir_all(&lib_dir)?;

    let mut out: Vec<LibraryItem> = Vec::new();
    for file in files {
        let source = file.to_string_lossy().to_string();
        if known.contains(&source) {
            if let Some(found) = existing.iter().find(|item| item.source == source) {
                out.push(found.clone());
            }
            continue;
        }
        let meta = match std::fs::metadata(&file) {
            Ok(meta) => meta,
            Err(_) => continue,
        };
        if meta.len() > MAX_LIBRARY_FILE_BYTES {
            continue;
        }
        if !(attachment::is_supported_text(&file) || attachment::is_image(&file)) {
            continue;
        }
        let Some(name) = file.file_name().and_then(|n| n.to_str()).map(|n| n.to_string()) else {
            continue;
        };
        let ext = file.extension().and_then(|e| e.to_str()).unwrap_or("bin");
        let target = lib_dir.join(format!("{}.{}", uuid::Uuid::new_v4().simple(), ext));
        if std::fs::copy(&file, &target).is_err() {
            continue;
        }
        let item = LibraryItem {
            id: uuid::Uuid::new_v4().to_string(),
            name,
            path: target.to_string_lossy().to_string(),
            mime: attachment::guess_mime(&file).to_string(),
            size_bytes: meta.len() as i64,
            source,
            created_at: now_ms(),
        };
        let write_item = item.clone();
        let write_ok = db::call(db, move |conn| store::insert_library_item(conn, &write_item))
            .await
            .is_ok();
        if !write_ok {
            let _ = std::fs::remove_file(&target);
            continue;
        }
        out.push(item);
    }
    Ok(out)
}

/// 从资料库移除条目，同时删掉应用数据目录里的副本。
#[tauri::command]
pub async fn library_remove(state: State<'_, AppState>, item_id: String) -> AppResult<()> {
    let db = state.db.clone();
    let id_for_lookup = item_id.clone();
    let item = db::call(&db, move |conn| store::get_library_item(conn, &id_for_lookup)).await?;
    let Some(item) = item else {
        return Err(AppError::Config("资料库条目不存在".into()));
    };
    db::call(&db, move |conn| store::delete_library_item(conn, &item_id)).await?;
    let _ = std::fs::remove_file(&item.path);
    Ok(())
}

/// 引用资料库条目到当前会话：把副本索引成该会话的附件（可被检索、可被引用）。
#[tauri::command]
pub async fn library_use(
    state: State<'_, AppState>,
    session_id: String,
    item_id: String,
) -> AppResult<AttachmentRecord> {
    let db = state.db.clone();
    let item = db::call(&db, move |conn| store::get_library_item(conn, &item_id)).await?;
    let Some(item) = item else {
        return Err(AppError::Config("资料库条目不存在".into()));
    };
    let path = PathBuf::from(&item.path);
    if !path.exists() {
        return Err(AppError::Config("资料库副本已丢失，请重新导入".into()));
    }
    // prepare（读文件/分块/向量化）在锁外完成，锁内只做写入。
    let sid_for_prepare = session_id.clone();
    let prepared = tokio::task::spawn_blocking(move || {
        attachment::prepare(&sid_for_prepare, &path)
    })
    .await
    .map_err(|e| AppError::Config(format!("资料库引用失败: {e}")))??;
    db::call(&db, move |conn| {
        if !store::session_exists(conn, &session_id)? {
            return Err(AppError::Config("会话不存在".into()));
        }
        attachment::commit(conn, prepared)
    })
    .await
}

/// 递归收集目录里的可入库文件（文本类与图片）。
fn collect_files(dir: &Path, out: &mut Vec<PathBuf>, depth: usize) {
    if depth > MAX_LIBRARY_DEPTH || out.len() >= MAX_LIBRARY_FILES {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, out, depth + 1);
        } else if path.is_file()
            && (attachment::is_supported_text(&path) || attachment::is_image(&path))
        {
            out.push(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::migrations;
    use std::sync::{Arc, Mutex};

    fn test_db() -> Db {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        migrations::run(&mut conn).unwrap();
        Arc::new(Mutex::new(conn))
    }

    #[tokio::test]
    async fn import_copies_file_and_dedupes_same_source() {
        let db = test_db();
        let root = std::env::temp_dir().join(format!("foru-lib-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&root).unwrap();
        let source = root.join("需求文档.md");
        std::fs::write(&source, "# 需求\n正文").unwrap();
        let data_dir = root.join("data");

        let items = import_paths(&db, &data_dir, &[source.to_string_lossy().to_string()])
            .await
            .unwrap();
        assert_eq!(items.len(), 1, "应导入 1 个文件");
        assert_eq!(items[0].name, "需求文档.md");
        assert!(
            Path::new(&items[0].path).exists(),
            "副本应落在应用数据目录: {}",
            items[0].path
        );

        // 同一个源路径再导入一次：返回同一条，不产生第二份副本。
        let again = import_paths(&db, &data_dir, &[source.to_string_lossy().to_string()])
            .await
            .unwrap();
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].id, items[0].id);
        assert_eq!(again[0].path, items[0].path);

        let stored = db::call(&db, move |conn| store::list_library_items(conn)).await.unwrap();
        assert_eq!(stored.len(), 1, "库里只应有一条记录");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn import_skips_unsupported_and_missing_paths() {
        let db = test_db();
        let root = std::env::temp_dir().join(format!("foru-lib-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&root).unwrap();
        let data_dir = root.join("data");

        // 不存在的路径 + 不支持的文件类型（.bin 不在可索引/图片范围内）。
        let missing = root.join("不存在.md");
        let binary = root.join("数据.bin");
        std::fs::write(&binary, [0u8, 1, 2]).unwrap();

        let items = import_paths(
            &db,
            &data_dir,
            &[
                missing.to_string_lossy().to_string(),
                binary.to_string_lossy().to_string(),
            ],
        )
        .await
        .unwrap();
        assert!(items.is_empty(), "缺文件与不支持的类型都不该入库");

        let _ = std::fs::remove_dir_all(&root);
    }
}
