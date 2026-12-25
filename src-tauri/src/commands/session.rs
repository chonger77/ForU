//! M3.2 会话 CRUD、M4.3 附件。

use tauri::State;

use crate::error::{AppError, AppResult};
use crate::infra::attachment;
use crate::infra::db;
use crate::infra::store;
use crate::state::AppState;
use crate::types::{AttachmentRecord, MessageRecord, SessionConfig, SessionDetail, SessionRecord, SessionSummary};

#[tauri::command]
pub async fn session_config_get(
    state: State<'_, AppState>,
    session_id: String,
) -> AppResult<SessionConfig> {
    let db = state.db.clone();
    db::call(&db, move |conn| store::get_session_config(conn, &session_id)).await
}

#[tauri::command]
pub async fn session_config_set(
    state: State<'_, AppState>,
    session_id: String,
    config: SessionConfig,
) -> AppResult<()> {
    let db = state.db.clone();
    db::call(&db, move |conn| store::set_session_config(conn, &session_id, &config)).await
}

#[tauri::command]
pub async fn session_list(
    state: State<'_, AppState>,
    query: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
) -> AppResult<Vec<SessionSummary>> {
    let db = state.db.clone();
    db::call(&db, move |conn| {
        store::list_sessions_page(conn, query.as_deref(), limit.unwrap_or(300), offset.unwrap_or(0))
    })
    .await
}

#[tauri::command]
pub async fn session_create(
    state: State<'_, AppState>,
    title: Option<String>,
) -> AppResult<SessionRecord> {
    let db = state.db.clone();
    let model_id = state.kv("active_model_id").ok().flatten();
    db::call(&db, move |conn| {
        store::create_session(conn, title.as_deref().unwrap_or("新对话"), model_id.as_deref())
    })
    .await
}

/// 从已有会话派生新会话（分支）：复制历史消息到新会话，写入血缘，原会话保持不变。
/// `upto_message_id` 可选，表示分叉点；助手消息会自动回退到用户提问。
/// 未传 title 时由 store 按分叉点内容智能命名。
#[tauri::command]
pub async fn session_fork(
    state: State<'_, AppState>,
    source_id: String,
    upto_message_id: Option<String>,
    title: Option<String>,
) -> AppResult<SessionRecord> {
    let db = state.db.clone();
    db::call(&db, move |conn| {
        store::fork_session(
            conn,
            &source_id,
            upto_message_id.as_deref(),
            title.as_deref().unwrap_or(""),
        )
    })
    .await
}

/// 顶栏"复制会话"：复制全部消息为独立副本，不写血缘（与派生分支区分）。
#[tauri::command]
pub async fn session_copy(
    state: State<'_, AppState>,
    source_id: String,
    title: Option<String>,
) -> AppResult<SessionRecord> {
    let db = state.db.clone();
    db::call(&db, move |conn| {
        store::copy_session(conn, &source_id, title.as_deref().unwrap_or(""))
    })
    .await
}

#[tauri::command]
pub async fn session_detail(
    state: State<'_, AppState>,
    session_id: String,
    // 0（默认）= 全量；>0 时只取最后 limit 条，配合前端「上滑加载更早消息」分页。
    // 其它调用方（父会话存在性校验等）不传 limit，行为不变。
    limit: Option<usize>,
) -> AppResult<SessionDetail> {
    let db = state.db.clone();
    db::call(&db, move |conn| {
        let detail = match limit {
            Some(n) if n > 0 => store::session_detail_tail(conn, &session_id, n)?,
            _ => store::session_detail(conn, &session_id)?,
        };
        detail.ok_or_else(|| AppError::Config("会话不存在".into()))
    })
    .await
}

/// 读取 `before_id` 锚点之前的更早一页消息（上滑加载历史）。
#[tauri::command]
pub async fn session_messages_before(
    state: State<'_, AppState>,
    session_id: String,
    before_id: String,
    limit: Option<usize>,
) -> AppResult<Vec<crate::types::MessageRecord>> {
    let limit = limit.unwrap_or(200);
    let db = state.db.clone();
    db::call(&db, move |conn| {
        store::list_messages_before(conn, &session_id, &before_id, limit)
    })
    .await
}

/// 删除指定消息（含）之后的所有消息，用于「重新生成」。
#[tauri::command]
pub async fn messages_truncate(
    state: State<'_, AppState>,
    message_id: String,
) -> AppResult<i64> {
    let db = state.db.clone();
    db::call(&db, move |conn| store::truncate_messages_from(conn, &message_id)).await
}

/// 删除单条消息（按 id）。用于消息气泡上的「删除」操作。
#[tauri::command]
pub async fn message_delete(state: State<'_, AppState>, message_id: String) -> AppResult<bool> {
    let db = state.db.clone();
    db::call(&db, move |conn| store::delete_message(conn, &message_id)).await
}

/// 回滚「编辑/重新生成」的破坏性截断：把快照消息批量插回。
/// edit/regenerate 先 truncate 再 send；send 失败时用本命令恢复被删的消息，
/// 避免用户原文因网络/引擎故障永久丢失。
#[tauri::command]
pub async fn messages_restore(
    state: State<'_, AppState>,
    messages: Vec<MessageRecord>,
    session_id: Option<String>,
    after_ms: Option<i64>,
) -> AppResult<()> {
    let db = state.db.clone();
    db::call(&db, move |conn| {
        // 编辑/重新生成失败时，后端 chat_send 已经插入了一条新用户消息。
        // 只把快照插回去会留下重复消息；这里按时间窗清掉本轮新增的消息。
        if let (Some(sid), Some(after)) = (session_id, after_ms) {
            let snapshot_ids: Vec<&str> = messages.iter().map(|m| m.id.as_str()).collect();
            let mut inserted: Vec<MessageRecord> = store::list_messages(conn, &sid)?
                .into_iter()
                .filter(|m| {
                    matches!(m.role.as_str(), "user" | "assistant")
                        && m.created_at >= after
                        && !snapshot_ids.contains(&m.id.as_str())
                })
                .collect();
            // 每类只清最早的一条：那是本轮失败 send 插入的用户消息，以及它在
            // 错误路径上已经落库的部分助手回答。旧实现只删 user，会把孤儿 assistant
            // 留在快照后面，刷新后多出一条没有对应提问的回答并污染后续历史。
            // 之后若有队列补发插入的新消息，不能误删。
            inserted.sort_by_key(|m| m.created_at);
            let mut user_done = false;
            let mut assistant_done = false;
            for msg in inserted {
                match msg.role.as_str() {
                    "user" if !user_done => {
                        user_done = true;
                        let _ = store::delete_message(conn, &msg.id)?;
                    }
                    "assistant" if !assistant_done => {
                        assistant_done = true;
                        let _ = store::delete_message(conn, &msg.id)?;
                    }
                    _ => {}
                }
                if user_done && assistant_done {
                    break;
                }
            }
        }
        for msg in &messages {
            store::insert_message(conn, msg)?;
        }
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn session_rename(
    state: State<'_, AppState>,
    session_id: String,
    title: String,
) -> AppResult<()> {
    let db = state.db.clone();
    db::call(&db, move |conn| store::rename_session(conn, &session_id, &title)).await
}

#[tauri::command]
pub async fn session_delete(state: State<'_, AppState>, session_id: String) -> AppResult<()> {
    let db = state.db.clone();
    db::call(&db, move |conn| store::delete_session(conn, &session_id)).await
}

/// 批量删除会话。
#[tauri::command]
pub async fn session_delete_many(
    state: State<'_, AppState>,
    session_ids: Vec<String>,
) -> AppResult<usize> {
    let db = state.db.clone();
    db::call(&db, move |conn| {
        let mut count = 0;
        for id in &session_ids {
            if store::delete_session(conn, id).is_ok() {
                count += 1;
            }
        }
        Ok(count)
    })
    .await
}

/// 导出会话为 Markdown 文本（返回内容，由前端落盘）。
/// 将会话导出内容直接写入用户选择的文件路径。
#[tauri::command]
pub async fn session_export_save(
    state: State<'_, AppState>,
    session_id: String,
    path: String,
) -> AppResult<()> {
    let content = session_export(state, session_id).await?;
    std::fs::write(&path, content)
        .map_err(|e| AppError::Io(format!("写入导出文件失败: {e}")))?;
    Ok(())
}

#[tauri::command]
pub async fn session_export(
    state: State<'_, AppState>,
    session_id: String,
) -> AppResult<String> {
    let db = state.db.clone();
    db::call(&db, move |conn| {
        let detail = store::session_detail(conn, &session_id)?
            .ok_or_else(|| AppError::Config("会话不存在".into()))?;
        let mut md = format!("# {}\n\n", detail.session.title);
        md.push_str(&format!(
            "> 导出时间：{} · 消息数：{}\n\n",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
            detail.messages.len()
        ));
        for message in detail.messages {
            let role = match message.role.as_str() {
                "user" => "👤 用户",
                "assistant" => "🤖 助手",
                "system" => "⚙️ 系统",
                "tool" => "🔧 工具",
                other => other,
            };
            md.push_str(&format!("## {role}\n\n{}\n\n", message.content));
            if let Some(thinking) = &message.thinking {
                if !thinking.trim().is_empty() {
                    md.push_str(&format!("<details><summary>思考过程</summary>\n\n{thinking}\n\n</details>\n\n"));
                }
            }
        }
        Ok(md)
    })
    .await
}

/// 批量导出多个会话到单个 Markdown 文件：前端只弹一次保存框，
/// 避免选 5 个会话就连续弹 5 个阻塞对话框。
#[tauri::command]
pub async fn session_export_batch_save(
    state: State<'_, AppState>,
    session_ids: Vec<String>,
    path: String,
) -> AppResult<usize> {
    let mut merged = format!("# ForU 对话批量导出\n\n> 导出时间：{} · 会话数：{}\n\n---\n\n",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
        session_ids.len(),
    );
    let mut exported = 0usize;
    for session_id in session_ids {
        match session_export(state.clone(), session_id).await {
            Ok(md) => {
                merged.push_str(&md);
                merged.push_str("\n---\n\n");
                exported += 1;
            }
            Err(e) => {
                // 单个会话失败不吞掉其余内容，末尾汇总给前端提示。
                merged.push_str(&format!("> 导出失败：{e}\n\n---\n\n"));
            }
        }
    }
    std::fs::write(&path, merged)
        .map_err(|e| AppError::Io(format!("写入批量导出文件失败: {e}")))?;
    Ok(exported)
}

#[tauri::command]
pub async fn session_set_model(
    state: State<'_, AppState>,
    session_id: String,
    model_id: String,
) -> AppResult<()> {
    let db = state.db.clone();
    db::call(&db, move |conn| {
        store::set_session_model(conn, &session_id, Some(&model_id))
    })
    .await
}

/// 读取某会话已保存的输入草稿；无草稿返回 None。
/// 前端切换会话时据此恢复输入框内容，避免草稿串写到其它会话。
#[tauri::command]
pub async fn chat_get_draft(
    state: State<'_, AppState>,
    session_id: String,
) -> AppResult<Option<String>> {
    let key = format!("draft:{session_id}");
    let db = state.db.clone();
    db::call(&db, move |conn| db::kv_get(conn, &key)).await
}

#[tauri::command]
pub async fn chat_set_draft(
    state: State<'_, AppState>,
    session_id: String,
    content: String,
) -> AppResult<()> {
    let key = format!("draft:{session_id}");
    let db = state.db.clone();
    db::call(&db, move |conn| {
        if content.trim().is_empty() {
            db::kv_delete(conn, &key)
        } else {
            db::kv_set(conn, &key, &content)
        }
    })
    .await
}

/// 读取某会话未发送的暂存（待发送图片 / 附件勾选 / 文件夹标签）JSON；无暂存返回 None。
/// 与草稿同理：图片 data URL 体积大，落盘只在切会话时做一次，不做高频防抖。
#[tauri::command]
pub async fn chat_get_staged(
    state: State<'_, AppState>,
    session_id: String,
) -> AppResult<Option<String>> {
    let key = format!("staged:{session_id}");
    let db = state.db.clone();
    db::call(&db, move |conn| db::kv_get(conn, &key)).await
}

#[tauri::command]
pub async fn chat_set_staged(
    state: State<'_, AppState>,
    session_id: String,
    content: String,
) -> AppResult<()> {
    let key = format!("staged:{session_id}");
    let db = state.db.clone();
    db::call(&db, move |conn| {
        if content.trim().is_empty() {
            db::kv_delete(conn, &key)
        } else {
            db::kv_set(conn, &key, &content)
        }
    })
    .await
}

#[tauri::command]
pub async fn app_set_open_session(
    state: State<'_, AppState>,
    session_id: String,
) -> AppResult<()> {
    state.kv_set("open_session_id", &session_id)
}

#[tauri::command]
pub async fn attachments_list(
    state: State<'_, AppState>,
    session_id: String,
) -> AppResult<Vec<AttachmentRecord>> {
    let db = state.db.clone();
    db::call(&db, move |conn| store::list_attachments(conn, &session_id)).await
}

#[tauri::command]
pub async fn attachment_ingest(
    state: State<'_, AppState>,
    session_id: String,
    path: String,
) -> AppResult<AttachmentRecord> {
    let db = state.db.clone();
    let path_buf = std::path::PathBuf::from(&path);
    let sid_for_prepare = session_id.clone();
    // 文件读 + 分块 + 向量化放到锁外，锁内只做批量写。
    let prepared = tokio::task::spawn_blocking(move || {
        attachment::prepare(&sid_for_prepare, &path_buf)
    })
    .await
    .map_err(|e| AppError::Config(format!("附件解析任务失败: {e}")))??;
    db::call(&db, move |conn| {
        if !store::session_exists(conn, &session_id)? {
            return Err(AppError::Config("会话不存在".into()));
        }
        attachment::commit(conn, prepared)
    })
    .await
}

#[tauri::command]
pub async fn attachment_delete(state: State<'_, AppState>, attachment_id: String) -> AppResult<()> {
    let db = state.db.clone();
    db::call(&db, move |conn| store::delete_attachment(conn, &attachment_id)).await
}

/// 判断路径是否为文件夹：拖入文件时需要区分「单个文件」与「整个文件夹」，
/// 前端没有文件系统权限，只能由后端判定。
#[tauri::command]
pub fn path_is_dir(path: String) -> bool {
    std::path::PathBuf::from(&path).is_dir()
}

/// 把本地图片文件读成 data URL，供拖入的图片进入「待发送队列」。
#[tauri::command]
pub async fn image_data_url(path: String) -> AppResult<String> {    use base64::Engine;
    let file = std::path::PathBuf::from(&path);
    if !file.is_file() {
        return Err(AppError::Config(format!("图片文件不存在: {path}")));
    }
    let meta = std::fs::metadata(&file)?;
    if meta.len() > 20 * 1024 * 1024 {
        return Err(AppError::Config("图片超过 20MB，无法作为视觉输入".into()));
    }
    let bytes = std::fs::read(&file)?;
    let mime = match file
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("bmp") => "image/bmp",
        // HEIC/HEIF 之前落进 _ 被标成 image/png，后端按 PNG 解码必然失败。
        // 标出真实 MIME，至少让不支持它的后端给出明确格式错误而非乱码。
        Some("heic") | Some("heif") => "image/heic",
        _ => "image/png",
    };
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Ok(format!("data:{mime};base64,{b64}"))
}

/// 读取本地文本类附件的内容，供预览面板展示。
///
/// 只放行能被解析成纯文本的类型（txt / md / json / csv / 代码等）：
/// PDF、压缩包这类二进制文件由调用方改用「用系统应用打开」。
#[tauri::command]
pub fn attachment_read_text(path: String) -> AppResult<String> {
    let file = std::path::PathBuf::from(&path);
    if !file.is_file() {
        return Err(AppError::Config(format!("文件不存在: {path}")));
    }
    let text = attachment::extract_text(&file)?;
    // 预览不需要全文：截断到 200KB，避免大文件把界面撑爆。
    const PREVIEW_MAX_CHARS: usize = 200_000;
    if text.chars().count() > PREVIEW_MAX_CHARS {
        let head: String = text.chars().take(PREVIEW_MAX_CHARS).collect();
        return Ok(format!("{head}\n\n…（内容过长，已截断）"));
    }
    Ok(text)
}

/// 用系统默认应用打开本地文件（预览面板里的兜底动作：PDF 等二进制类型）。
#[tauri::command]
pub fn open_local_file(path: String) -> AppResult<()> {
    let target = std::path::PathBuf::from(&path);
    if !target.exists() {
        return Err(AppError::Config("文件不存在".into()));
    }
    #[cfg(target_os = "macos")]
    let spawned = std::process::Command::new("open").arg(&target).spawn();
    #[cfg(target_os = "windows")]
    let spawned = std::process::Command::new("cmd")
        .args(["/C", "start", ""])
        .arg(&target)
        .spawn();
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let spawned = std::process::Command::new("xdg-open").arg(&target).spawn();
    spawned.map_err(|e| AppError::Io(format!("打开文件失败: {e}")))?;
    Ok(())
}

/// 保存前端粘贴/拖入的图片（base64）为本地文件并登记为附件。
#[tauri::command]
#[allow(unused_variables)]
pub async fn attachment_save_image(
    state: State<'_, AppState>,
    session_id: String,
    name: String,
    data: String,
) -> AppResult<crate::types::AttachmentRecord> {
    use base64::Engine;

    // 去掉 data URL 前缀（如 data:image/png;base64,）。
    let raw = data
        .split_once(',')
        .map(|(_, rest)| rest)
        .unwrap_or(&data)
        .trim();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(raw)
        .map_err(|e| AppError::Config(format!("图片数据无效: {e}")))?;
    if bytes.is_empty() {
        return Err(AppError::Config("图片数据为空".into()));
    }
    // 上限 20MB，防止异常载荷。
    if bytes.len() > 20 * 1024 * 1024 {
        return Err(AppError::Config("图片超过 20MB，无法处理".into()));
    }
    let mime = if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        "png"
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "jpg"
    } else if bytes.starts_with(b"GIF8") {
        "gif"
    } else {
        "png"
    };
    let attach_dir = state.paths.data_dir.join("attachments");
    std::fs::create_dir_all(&attach_dir)?;
    let file_name = format!("{}.{}", uuid::Uuid::new_v4().simple(), mime);
    let target = attach_dir.join(&file_name);
    std::fs::write(&target, &bytes)?;

    let db = state.db.clone();
    let session_id_for_ingest = session_id.clone();
    let target_for_cleanup = target.clone();
    let target_for_prepare = target.clone();
    // prepare（文件读/分块/向量化）在锁外完成，锁内只做批量写。
    let prepared = tokio::task::spawn_blocking(move || {
        attachment::prepare(&session_id_for_ingest, &target_for_prepare)
    })
    .await
    .map_err(|e| AppError::Config(format!("附件解析任务失败: {e}")))?;
    match prepared {
        Ok(prepared) => {
            let sid = session_id.clone();
            match db::call(&db, move |conn| {
                if !store::session_exists(conn, &sid)? {
                    return Err(AppError::Config("会话不存在".into()));
                }
                attachment::commit(conn, prepared)
            })
            .await
            {
                Ok(record) => Ok(record),
                Err(e) => {
                    let _ = std::fs::remove_file(&target_for_cleanup);
                    Err(e)
                }
            }
        }
        Err(e) => {
            let _ = std::fs::remove_file(&target_for_cleanup);
            Err(e)
        }
    }
}

/// 递归导入本地文件夹中的可索引文件与图片。
#[tauri::command]
pub async fn attachment_import_folder(
    state: State<'_, AppState>,
    session_id: String,
    path: String,
) -> AppResult<Vec<crate::types::AttachmentRecord>> {
    let root = std::path::PathBuf::from(&path);
    if !root.is_dir() {
        return Err(AppError::Config("所选路径不是文件夹".into()));
    }
    let mut files = Vec::new();
    collect_files(&root, &root, &mut files, 0);
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let db = state.db.clone();
    let sid = session_id.clone();
    // 会话存在性先校验一次（短事务），避免对整批文件白做重计算。
    let session_ok = db::call(&db, move |conn| store::session_exists(conn, &sid)).await?;
    if !session_ok {
        return Err(AppError::Config("会话不存在".into()));
    }
    // 所有文件的读取/分块/向量化在锁外完成：一个 8MB 文件曾占锁数十秒，
    // 批量导入更会把锁攥到所有文件处理完，期间全部 DB 命令排队。
    let prepared = tokio::task::spawn_blocking(move || {
        files
            .into_iter()
            .filter_map(|file| attachment::prepare(&session_id, &file).ok())
            .collect::<Vec<_>>()
    })
    .await
    .map_err(|e| AppError::Config(format!("附件解析任务失败: {e}")))?;
    // 逐文件提交为多条短事务：单文件失败不阻断整批，且每条写完立即释放锁。
    let mut out = Vec::new();
    for item in prepared {
        if let Ok(record) = db::call(&db, move |conn| attachment::commit(conn, item)).await {
            out.push(record);
        }
    }
    Ok(out)
}

fn collect_files(
    root: &std::path::Path,
    dir: &std::path::Path,
    out: &mut Vec<std::path::PathBuf>,
    depth: usize,
) {
    if depth > 3 || out.len() >= 50 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(root, &path, out, depth + 1);
        } else if path.is_file() {
            let supported = crate::infra::attachment::is_supported_text(&path)
                || crate::infra::attachment::is_image(&path);
            if supported && path != root {
                out.push(path);
            }
        }
    }
}

#[tauri::command]
pub async fn rag_preview(
    state: State<'_, AppState>,
    session_id: String,
    query: String,
) -> AppResult<Vec<serde_json::Value>> {
    let db = state.db.clone();
    db::call(&db, move |conn| {
        let rows = store::search_chunks(conn, &session_id, &query, 8)?;
        Ok(rows
            .into_iter()
            .map(|(text, score)| {
                serde_json::json!({ "text": text, "score": score })
            })
            .collect())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::image_data_url;

    #[tokio::test]
    async fn heic_keeps_real_mime_instead_of_being_labeled_png() {
        let dir = std::env::temp_dir().join(format!("foru_heic_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("photo.HEIC");
        std::fs::write(&file, b"fake-heic-bytes").unwrap();
        let url = image_data_url(file.to_str().unwrap().to_string())
            .await
            .unwrap();
        assert!(
            url.starts_with("data:image/heic;base64,"),
            "HEIC 不能落进 _ 分支被标成 image/png，否则视觉后端按 PNG 解码必然失败"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
