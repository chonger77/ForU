//! 应用入口：插件、数据库初始化、崩溃标记、孤儿回收、命令注册。

mod api_server;
mod cli;
mod commands;
mod config;
mod constants;
mod engine;
mod error;
mod infra;
mod platform;
mod state;
mod types;

/// CLI 二进制入口：由 `src/bin/foru.rs` 调用，返回进程退出码。
pub fn run_cli(args: Vec<String>) -> i32 {
    cli::run(args)
}

use std::sync::atomic::{AtomicBool, Ordering};

use tauri::{Emitter, Manager};

use state::AppPaths;

/// 退出流程门闩：第一次 ExitRequested 只拦截并启动清理；
/// 清理线程调用 exit(0) 触发的第二次 ExitRequested 必须放行，否则进程常驻。
static EXIT_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

/// 关闭行为的内存缓存。主线程窗口事件回调禁止同步访问 DB——DB 全局锁可能被
/// 耗时查询/扫描/向量化长期持有，主线程等锁会直接表现为 macOS 沙滩球、窗口无响应。
/// 启动时读一次，设置变更时由 settings_set 更新。默认 hide，保证红叉永远有响应。
pub(crate) static CLOSE_ACTION_HIDE: AtomicBool = AtomicBool::new(true);

/// 启动期致命错误只弹一次对话框，避免 build 失败与 setup 失败重复弹框。
static STARTUP_ERROR_SHOWN: AtomicBool = AtomicBool::new(false);

/// 启动期致命错误的用户可见出口：写错误报告到日志目录 + 弹原生系统对话框。
///
/// 不能用 tauri_plugin_dialog 的 blocking_show——setup 运行在主线程，会冻结应用，
/// 且应用随后退出会带走对话框。改用独立的 osascript 弹框，生命周期不依赖本进程。
fn show_startup_fatal(log_dir: Option<&std::path::Path>, title: &str, detail: &str) {
    log::error!("{title}: {detail}");
    if STARTUP_ERROR_SHOWN.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Some(dir) = log_dir {
        let _ = std::fs::create_dir_all(dir);
        let report = dir.join("startup-error.txt");
        let body = format!("{title}\n\n{detail}\n");
        let _ = std::fs::write(&report, body);
        log::error!("启动错误报告已写入 {}", report.display());
    }
    #[cfg(target_os = "macos")]
    {
        // AppleScript 字符串转义：反斜杠与双引号；换行在 dialog 文本里用空格代替。
        let escaped = detail
            .lines()
            .take(4)
            .collect::<Vec<_>>()
            .join(" ")
            .replace('\\', "\\\\")
            .replace('"', "\\\"");
        let title_escaped = title.replace('\\', "\\\\").replace('"', "\\\"");
        let script = format!(
            "display dialog \"{title_escaped}\\n\\n{escaped}\" buttons {{\"确定\"}} default button 1 with icon stop"
        );
        let _ = std::process::Command::new("osascript")
            .arg("-e")
            .arg(script)
            .spawn();
    }
    #[cfg(not(target_os = "macos"))]
    {
        eprintln!("[{title}] {detail}");
    }
}

/// 读取缓存的关闭行为：只碰原子变量，绝不访问 DB。
fn close_action_hide() -> bool {
    CLOSE_ACTION_HIDE.load(Ordering::Acquire)
}

fn init_tracing(path: &std::path::Path) {
    let file = match std::fs::OpenOptions::new().create(true).append(true).open(path) {
        Ok(file) => file,
        Err(err) => {
            log::warn!("无法创建引擎追踪日志 {}: {err}", path.display());
            return;
        }
    };
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    if let Err(err) = tracing_subscriber::fmt()
        .json()
        .flatten_event(true)
        .with_env_filter(filter)
        .with_writer(file)
        .try_init()
    {
        log::warn!("初始化 tracing 失败: {err}");
    }
}

fn begin_exit_cleanup(app_handle: &tauri::AppHandle, state: &state::AppState) {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let app_handle = app_handle.clone();
    let engine = state.engine.clone();
    let downloads = state.downloads.clone();
    let services = state.services.clone();
    let api = state.api.clone();
    let db = state.db.clone();
    std::thread::spawn(move || {
        // 1. 取消在途下载，避免退出后 .part 文件继续写盘。
        downloads.cancel_all();
        // 2. 关闭本应用对外暴露的 API 服务（axum 监听任务），释放端口。
        //    必须在 exit 前发信号，否则整个清理线程只有几秒且端口靠进程退出才释放。
        api.stop_sync();
        // 3. 模型与服务并行收尾：内置推理引擎（含所有残留子进程）与外部服务
        //    （含 Ollama 驻留模型卸载、本应用 spawn 的服务进程停止）。
        let (tx, rx) = mpsc::channel();
        let engine_tx = tx.clone();
        std::thread::spawn(move || {
            engine.shutdown_all();
            let _ = engine_tx.send(());
        });
        std::thread::spawn(move || {
            services.stop_all_on_exit(Duration::from_secs(4));
            let _ = tx.send(());
        });

        let deadline = Instant::now() + Duration::from_secs(6);
        for _ in 0..2 {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() || rx.recv_timeout(remaining).is_err() {
                break;
            }
        }
        if let Ok(conn) = db.lock() {
            let _ = infra::db::kv_set(&conn, "clean_exit", "1");
        }
        app_handle.exit(0);
    });
}

/// 把主窗口带回前台：从最小化 / 隐藏状态恢复到可交互。
///
/// 供两处共用：
/// - 二次启动（single-instance 插件回调）
/// - macOS 点击 Dock 图标（RunEvent::Reopen）
///
/// macOS 上 tao 的 `applicationShouldHandleReopen` 在窗口全部最小化时返回
/// `has_visible_windows = false`，系统因此不会自动恢复最小化的窗口；必须
/// 在应用侧显式 unminimize/show/focus，否则点 Dock 图标没有任何反应。
fn restore_main_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        // 顺序：先解除最小化，再显示（覆盖 hide 与 minimize 两种隐藏态），最后聚焦。
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

pub fn run() {
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            restore_main_window(app);
        }))
        .plugin(
            tauri_plugin_log::Builder::new()
                .level(log::LevelFilter::Info)
                .build(),
        )
        .plugin(tauri_plugin_dialog::init())
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if window.label() != "main" {
                    return;
                }
                if close_action_hide() {
                    // 关键：只阻止窗口销毁，改以 hide 隐藏。窗口对象保留后，
                    // 点击 Dock 图标的 Reopen 事件才能 show() 恢复；若放行销毁，
                    // 窗口对象没了，show() 无效，表现就是「图标还在但点不开」。
                    api.prevent_close();
                    let _ = window.hide();
                }
                // quit 模式不拦截：窗口正常关闭 → 触发 ExitRequested → begin_exit_cleanup。
            }
        })
        .setup(|app| {
            let paths = AppPaths::resolve(&app.handle())?;
            init_tracing(&paths.logs_dir.join("engine-trace.log"));
            let mut conn = match infra::db::open(&paths.db_path) {
                Ok(conn) => conn,
                Err(err) => {
                    show_startup_fatal(
                        Some(&paths.logs_dir),
                        "启动失败：无法打开数据库",
                        &format!(
                            "数据库路径：{}\n错误：{err}\n\n请确认该目录可写。若数据库文件损坏，可先备份该文件再删除，应用会重建新库。详见日志目录下的 startup-error.txt。",
                            paths.db_path.display()
                        ),
                    );
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::Other,
                        format!("打开数据库失败: {err}"),
                    )
                    .into());
                }
            };
            if let Err(err) = infra::migrations::run(&mut conn) {
                show_startup_fatal(
                    Some(&paths.logs_dir),
                    "启动失败：数据库迁移出错",
                    &format!(
                        "数据库路径：{}\n错误：{err}\n\n建议：备份该文件（重命名为 .bak）后重新启动，应用会创建全新数据库。原有会话将无法恢复，请勿直接删除备份。详见 startup-error.txt。",
                        paths.db_path.display()
                    ),
                );
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    format!("数据库迁移失败: {err}"),
                )
                .into());
            }

            // 凭据迁移状态协调需要读取全部已知凭据来判断现状，属于 Keychain 访问。
            // 不再在启动期自动执行，改为用户在「设置 → 凭据与恢复」中主动点击
            // 「重新协调迁移状态」时触发（IPC：secret_migration_reconcile），
            // 避免每次启动都因自动探测凭据触发系统授权弹窗。

            // 启动时读一次关闭行为到内存缓存，主线程红叉回调只读原子变量。
            CLOSE_ACTION_HIDE.store(
                commands::settings::load_config(&conn).close_action != "quit",
                Ordering::Release,
            );

            let previous_clean = infra::db::kv_get(&conn, "clean_exit")
                .unwrap_or(None)
                .unwrap_or_else(|| "1".into());
            let crashed = previous_clean == "0";
            infra::db::kv_set(&conn, "crash_recovered", if crashed { "1" } else { "0" })?;
            // 启动即标记“未正常退出”，正常退出时由 RunEvent 改回 1。
            infra::db::kv_set(&conn, "clean_exit", "0")?;
            if crashed {
                log::warn!("检测到上次异常退出，启用崩溃恢复提示");
            }

            // P3.2 B1：幂等协调上次遗留的任务状态。进程退出会丢弃所有
            // CancelToken / 审批 waiter，任何 running/waiting_approval 都是孤儿态，
            // 统一标记为 failed 并记录原因，绝不自动恢复审批等待。
            match infra::task::recover_interrupted(&conn) {
                Ok(recovered) => {
                    if recovered > 0 {
                        log::warn!("启动协调：已终止 {recovered} 个上次未完成的任务");
                    }
                }
                Err(err) => {
                    // 修复三：恢复失败必须留痕，不能静默吞掉（否则孤儿任务状态不可见）。
                    log::error!("启动协调失败：无法标记上次未完成的任务，原因: {}", err.message());
                }
            }

            // P3.2 B3：进程重启后内存 waiter 全部丢失，遗留的 pending 审批不可能
            // 再被真实用户决策。统一标记为 expired（decision=restart），保留历史记录
            // 供 UI 回放；绝不假装 waiter 仍存在，也绝不恢复任何受保护工具的执行。
            match infra::approval::expire_stale_pending(&conn, infra::fsutil::now_ms()) {
                Ok(expired) => {
                    if expired > 0 {
                        log::warn!("启动协调：已失效 {expired} 个上次遗留的待审批请求");
                    }
                }
                Err(err) => {
                    log::error!("审批失效协调失败：{}", err.message());
                }
            }

            // 回收上次残留的推理进程（不阻塞 UI 启动）。
            // 必须同时做「按 pid 文件精确回收」和「全量扫描兜底」：engine.pid 是单一
            // 共享文件，会被后续加载覆盖、被停止删除；多模型/切换/孤儿场景下它已无
            // 法指向真正的残留进程（现场 PID 13963 mlx_vlm 跨会话占 6GB）。全量扫描
            // 按数据目录 + 后端标记双条件识别，不误杀外部 Ollama / LM Studio。
            let pid_file = paths.engine_pid_file.clone();
            let data_dir = paths.data_dir.clone();
            std::thread::spawn(move || {
                engine::reaper::reap_startup(&pid_file, &data_dir);
            });

            let app_state = state::AppState::new(&app.handle(), conn, paths)?;

            // MCP：后台连接用户已配置的服务器并缓存工具清单。失败只影响工具可用性，
            // 不阻塞应用启动（第三方服务可能尚未运行，用户可在设置页手动重试）。
            {
                let data_dir = app_state.paths.data_dir.clone();
                tauri::async_runtime::spawn(async move {
                    infra::mcp::set_data_dir(&data_dir);
                    infra::lsp::set_data_dir(&data_dir);
                    if let Err(error) = infra::mcp::refresh().await {
                        log::warn!("MCP 工具刷新失败：{}", error.message());
                    }
                });
            }

            // 下载策略：并发数与限速沿用上次保存的配置（保存时由 settings_set 热更新）。
            {
                let db = app_state.db.clone();
                let downloads = app_state.downloads.clone();
                tauri::async_runtime::spawn(async move {
                    if let Ok(settings) =
                        infra::db::call(&db, |conn| Ok(commands::settings::load_config(conn))).await
                    {
                        downloads.set_concurrency(settings.download_concurrency as usize);
                        infra::downloader::set_rate_limit_bps(
                            settings.download_rate_limit_kbps as u64 * 1024,
                        );
                    }
                });
            }

            // 空闲自动卸载守护：定期读取设置中的 idleTimeoutMinutes，
            // 若引擎就绪且超过阈值无对话活动，则自动停止引擎释放内存。
            {
                let engine = app_state.engine.clone();
                let db = app_state.db.clone();
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    loop {
                        tokio::time::sleep(std::time::Duration::from_secs(
                            constants::IDLE_CHECK_INTERVAL_SECS,
                        ))
                        .await;
                        let db_ref = &db;
                        // 空闲守护只读普通字段（api_enabled / idle_timeout_minutes），
                        // 用 load_config 避免每 30 秒隐式访问 Keychain。
                        let settings = match infra::db::call(db_ref, |c| {
                            Ok(commands::settings::load_config(c))
                        })
                        .await
                        {
                            Ok(v) => v,
                            Err(_) => continue,
                        };
                        // API 对外服务期间永不空闲卸载：外部 agent 的下一次请求
                        // 随时可能到达，卸载会让调用方拿到 503。
                        if settings.api_enabled {
                            continue;
                        }
                        let minutes = settings.idle_timeout_minutes;
                        if minutes == 0 || engine.status().state != "ready" || engine.chat_busy() {
                            // 对话/标题生成/能力探测占用唯一槽位时绝不卸载：
                            // 一轮长回答可能几分钟没有 delta，不能按「空闲」误杀。
                            continue;
                        }
                        let now_ms = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_millis() as u64)
                            .unwrap_or(0);
                        let idle_ms = now_ms.saturating_sub(engine.last_activity_ms());
                        if idle_ms >= minutes as u64 * 60_000 {
                            if engine.stop().await.is_ok() {
                                log::info!("引擎空闲 {minutes} 分钟，已自动卸载");
                                let _ = handle.emit(
                                    "engine:idle-unloaded",
                                    serde_json::json!({ "minutes": minutes }),
                                );
                            }
                        }
                    }
                });
            }

            // 启动不自动加载模型：active_model_id / active_target 只用于恢复
            // 「上次选择」，绝不据此拉起推理进程。模型服务占用 GB 级内存/显存，
            // 开机自动加载会导致启动后长期驻留、电脑卡顿。
            // 加载时机只保留两处用户主动行为：
            //   1) 用户在模型库/选择器主动点击加载或切换；
            //   2) 用户首次发送消息时由 chat 链路按需 ensure_ready()。
            // 前端 App.tsx 启动时仅调用 engineStatus() 同步展示状态（idle 即未加载）。

            // 按设置恢复对外 API 服务（开关/端口/Key 变更由 settings_set 实时重启）。
            {
                let api = app_state.api.clone();
                let engine = app_state.engine.clone();
                let db = app_state.db.clone();
                tauri::async_runtime::spawn(async move {
                    let config = infra::db::call(&db, |conn| {
                        // 默认关闭 API 服务时只读 SQLite、零 Keychain 访问；
                        // 仅当用户显式开启 API 服务才读取一次真实 Key 启动监听。
                        Ok(commands::settings::api_config_for_startup(conn))
                    })
                    .await;
                    match config {
                        Ok(config) => {
                            if let Err(err) = api.apply(engine, config).await {
                                log::warn!("API 服务启动失败: {}", err.message());
                            }
                        }
                        Err(err) => log::warn!("读取 API 设置失败: {}", err.message()),
                    }
                });
            }

            app.manage(app_state);
            log::info!("应用启动完成");
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::ping,
            commands::open_external_url,
            commands::cli::cli_status,
            commands::cli::cli_install,
            commands::cli::cli_agents,
            commands::engine_status,
            commands::engine_diagnose_phase,
            commands::engine_switch,
            commands::model_max_context,
            commands::engine_stop,
            commands::engine_stop_all,
            commands::engine_list_models,
            commands::engine_logs,
            commands::engine_probe,
            commands::engine_set_capabilities,
            commands::catalog::catalog_search,
            commands::catalog::embedding_check,
            commands::catalog::catalog_gguf_files,
            commands::catalog::catalog_resolve,
            commands::catalog::catalog_local_hits,
            commands::catalog::service_status,
            commands::catalog::service_start,
            commands::catalog::service_stop,
            commands::providers::provider_list,
            commands::providers::provider_save,
            commands::providers::provider_delete,
            commands::providers::provider_models,
            commands::providers::provider_service_status,
            commands::providers::provider_service_start,
            commands::providers::provider_service_stop,
            commands::hw::hw_probe,
            commands::library::library_list,
            commands::library::library_import,
            commands::library::library_remove,
            commands::library::library_use,
            commands::mirrors::mirror_catalog,
            commands::mirrors::mirror_bootstrap,
            commands::mirrors::mirror_config_get,
            commands::mirrors::mirror_status,
            commands::mirrors::mirror_plan,
            commands::mirrors::mirror_apply,
            commands::mirrors::mirror_restore,
            commands::mirrors::mirror_probe,
            commands::mirrors::mirror_cache_scan,
            commands::mirrors::mirror_cache_clean,
            commands::mirrors::mirror_export_script,
            commands::chat::chat_send,
            commands::chat::chat_cancel,
            // P3.2 B1：Agent Task（会话即任务）
            commands::task::task_create,
            commands::task::task_list,
            commands::task::task_detail,
            commands::task::task_status,
            commands::task::task_continue,
            commands::task::task_cancel,
            // P3.2 B2：任务活动记录
            commands::task::task_activity_list,
            // P3.2 B3：任务审批持久化记录
            commands::task::task_approval_list,
            commands::task::task_approval_has_pending,
            // P3.2 B4：任务文件变更记录（含 B6 预留查询）
            commands::task::task_file_change_list,
            commands::task::task_file_change_has_changes,
            commands::task::task_file_change_latest_hash,
            commands::task::task_file_change_history,
            // P3.2 B5：任务文件差异（只读 Diff，不实现恢复）
            commands::task::task_file_diff_list,
            commands::task::task_file_diff_detail,
            commands::task::task_file_diff_current,
            commands::task::task_restore_preview,
            commands::task::task_restore_execute,
            commands::task::task_restore_history,
            commands::chat::chat_compress,
            commands::chat::chat_summary_get,
            commands::chat::chat_plan_get,
            commands::chat::session_generate_title,
            commands::session::session_list,
            commands::session::session_create,
            commands::session::session_fork,
            commands::session::session_copy,
            commands::session::session_detail,
            commands::session::session_messages_before,
            commands::session::messages_truncate,
            commands::session::messages_restore,
            commands::session::message_delete,
            commands::session::session_rename,
            commands::session::session_delete,
            commands::session::session_set_model,
            commands::session::chat_get_draft,
            commands::session::chat_set_draft,
            commands::session::chat_get_staged,
            commands::session::chat_set_staged,
            commands::session::app_set_open_session,
            commands::session::attachments_list,
            commands::session::attachment_ingest,
            commands::session::attachment_delete,
            commands::session::attachment_save_image,
            commands::session::image_data_url,
            commands::session::attachment_read_text,
            commands::session::open_local_file,
            commands::session::path_is_dir,
            commands::session::attachment_import_folder,
            commands::session::session_delete_many,
            commands::session::session_config_get,
            commands::session::session_config_set,
            commands::session::session_export,
            commands::session::session_export_save,
            commands::session::session_export_batch_save,
            commands::session::rag_preview,
            commands::workspace::workspace_scan,
            commands::workspace::workspace_mentions,
            commands::workspace::agent_approval_respond,
            commands::workspace::agent_undo_batch,
            commands::workspace::workspace_git_check,
            commands::workspace::workspace_git_diff,
            commands::workspace::workspace_git_hunks,
            commands::workspace::workspace_revert_hunk,
            commands::workspace::workspace_task_run,
            commands::workspace::workspace_diagnostics,
            commands::workspace::workspace_diagnostics_command,
            commands::workspace::workspace_read_file,
            commands::workspace::workspace_list_files,
            commands::workspace::workspace_git_stage,
            commands::workspace::workspace_git_commit,
            commands::workspace::workspace_create_rules,
            commands::workspace::workspace_memory_get,
            commands::workspace::workspace_memory_set,
            commands::workspace::checkpoint_list,
            commands::workspace::checkpoint_create,
            commands::workspace::checkpoint_diff,
            commands::workspace::checkpoint_restore,
            commands::workspace::checkpoint_delete,
            commands::workspace::checkpoint_clear,
            commands::workspace::agent_check_state,
            commands::workspace::agent_check_clear,
            commands::workspace::workspace_write_file,
            commands::mcp::mcp_list_servers,
            commands::mcp::mcp_save_servers,
            commands::mcp::mcp_refresh,
            commands::mcp::mcp_statuses,
            commands::mcp::mcp_tools,
            commands::lsp::lsp_list_servers,
            commands::lsp::lsp_save_servers,
            commands::lsp::lsp_refresh,
            commands::lsp::lsp_statuses,
            commands::worktree::worktree_list,
            commands::worktree::worktree_status,
            commands::worktree::worktree_diff,
            commands::worktree::worktree_create,
            commands::worktree::worktree_switch,
            commands::worktree::worktree_merge,
            commands::worktree::worktree_remove,
            commands::model::model_list,
            commands::model::model_scan,
            commands::model::model_catalog,
            commands::model::model_profiles,
            commands::model::model_recommend,
            commands::model::model_import,
            commands::model::model_delete,
            commands::model::model_reveal,
            commands::model::model_external,
            commands::download::download_start,
            commands::download::download_cancel,
            commands::download::download_disk_space,
            commands::download::download_purge,
            commands::download::download_pause,
            commands::download::download_resume,
            commands::download::download_active,
            commands::download::download_catalog,
            commands::download::download_models_dir,
            commands::download::download_downloads_dir,
            commands::download::download_part_size,
            commands::download::download_open_dir,
            commands::download::download_open_task_dir,
            commands::settings::settings_get,
            commands::settings::settings_set,
            commands::settings::api_key_generate,
            commands::settings::db_vacuum,
            commands::settings::autostart_enabled,
            commands::settings::autostart_set,
            commands::settings::onboarding_state,
            commands::settings::onboarding_complete,
            commands::settings::boot_state,
            commands::settings::crash_recover_ack,
            commands::runtime::runtime_list,
            commands::runtime::runtime_config_get,
            commands::runtime::runtime_config_set,
            commands::runtime::runtime_check_updates,
            commands::runtime::runtime_llamacpp_versions,
            commands::runtime::runtime_versions,
            commands::runtime::runtime_install,
            commands::runtime::runtime_arch_support,
            commands::runtime::runtime_probe_service,
            commands::runtime::runtime_restart_service,
            commands::diagnostics::diagnostics_selfcheck,
            commands::diagnostics::diagnostics_export,
            commands::diagnostics::diagnostics_reveal_export,
            commands::diagnostics::diagnostics_logs,
            commands::diagnostics::diagnostics_traces,
            commands::config::config_schemas,
            commands::config::config_list,
            commands::config::config_list_all,
            commands::config::config_get,
            commands::config::config_resolve,
            commands::config::config_set,
            commands::config::config_set_many,
            commands::config::config_delete,
            commands::config::config_history,
            commands::config::config_export,
            commands::config::config_import,
            commands::config::config_scope_valid,
            commands::config::config_scopes,
            commands::config::secret_get,
            commands::config::secret_set,
            commands::config::secret_delete,
            commands::config::secret_exists,
            commands::config::secret_backend,
            commands::config::secret_status,
            commands::config::secret_migration_list,
            commands::config::secret_migration_status,
            commands::config::secret_migration_mark_recovered,
            commands::config::secret_migration_reconcile,
            commands::config::secret_integrity_check,
            commands::config::secret_integrity_repair,
            commands::config::secret_recovery_list,
            commands::config::secret_recovery_export,
            commands::config::secret_recovery_import,
        ]);

    let app = match builder.build(tauri::generate_context!()) {
        Ok(app) => app,
        Err(err) => {
            // 不再 .expect() panic 直接终止：给用户可见的失败原因，保留日志。
            show_startup_fatal(
                None,
                "启动失败：应用初始化出错",
                &format!("{err}\n\n请查看日志文件了解详情，必要时重新安装应用。"),
            );
            log::error!("启动 Tauri 失败: {err}");
            std::process::exit(1);
        }
    };

    app.run(|app_handle, event| match event {
        tauri::RunEvent::ExitRequested { api, .. } => {
            // 第一次：拦截，跑清理；清理线程末尾会再次 exit(0)。
            // 第二次（以及清理线程触发的那次）：门闩已置位，直接放行真正退出。
            // 旧实现无条件 prevent_exit，导致清理线程调用 exit(0) 又被否决，
            // 窗口关了但进程常驻、模型与显存不释放。
            if EXIT_IN_PROGRESS.swap(true, Ordering::SeqCst) {
                return; // 不调用 prevent_exit，让本次退出请求走完
            }
            api.prevent_exit();
            if let Some(state) = app_handle.try_state::<state::AppState>() {
                begin_exit_cleanup(app_handle, &state);
            } else {
                // 状态尚未注册，没有可清理的资源，直接放行退出。
                app_handle.exit(0);
            }
        }
        #[cfg(target_os = "macos")]
        tauri::RunEvent::Reopen { .. } => restore_main_window(app_handle),
        _ => {}
    });
}
