//! 设置 / 首次引导 / 崩溃恢复状态（M3.4 / M3.5）。

use rusqlite::Connection;
use tauri::State;

use crate::error::AppResult;
use crate::infra::db;
use crate::state::AppState;
use crate::constants::DEFAULT_SYSTEM_PROMPT;
use crate::types::{AppSettings, BootState};

pub const SETTINGS_KEY: &str = "settings";
/// 一次性迁移标记：是否已把旧版隐藏的 prompt / 旧 max_tokens 显式化。
/// 存在该标记后，load() 完全信任存储值（包括用户主动清空的 system_prompt），
/// 否则「用户清空 → 保存 → 再进入设置页」会被反复回填默认值。
const SETTINGS_MIGRATED_KEY: &str = "settings.prompt_migrated_v1";
/// 一次性迁移标记：思考开关的出厂默认值由「开启」改为「关闭」（快速响应）。
/// 独立成键，避免被 prompt_migrated_v1 挡住——老用户早已打过那个标记，
/// 若共用会永远迁移不到新的快速默认值。只执行一次，之后完全尊重用户选择。
const THINKING_FAST_DEFAULT_KEY: &str = "settings.thinking_fast_default_v1";
/// 一次性迁移标记：全局默认思考改为「开启 + 等级高」。
const THINKING_HIGH_DEFAULT_KEY: &str = "settings.thinking_high_default_v1";
/// 一次性迁移标记：全局默认思考改为「跟随模型」（auto）。
/// 模型的思考默认值因架构/模板而异，硬编码 high 会让本不思考的模型被强行注入参数。
const THINKING_AUTO_DEFAULT_KEY: &str = "settings.thinking_auto_default_v1";
/// 一次性迁移标记：空闲卸载的出厂默认值由「15 分钟」改为「常驻」（0 = 从不卸载）。
/// 实测模型冷加载约 12-20s，是「发送后第一个字很慢」的主要来源；常驻后发消息
/// 直接命中已加载引擎。只改写从未保存过设置的用户（他们的 15 是旧出厂值而非
/// 主动选择）；保存过设置的用户视为显式选择，完整保留。
const IDLE_KEEP_RESIDENT_KEY: &str = "settings.idle_keep_resident_v1";
/// 一次性迁移标记：API 服务出厂默认关闭。开启后引擎不会空闲卸载、且占用本地端口，
/// 对只在本机使用的助手应默认关闭。独立成键，只执行一次，之后完全尊重用户选择。
const API_DEFAULT_OFF_KEY: &str = "settings.api_default_off_v1";

pub fn load(conn: &Connection) -> AppSettings {
    let mut settings = db::kv_get(conn, SETTINGS_KEY)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<AppSettings>(&raw).ok())
        .unwrap_or_default();
    // 出厂默认迁移必须落库：用户不点「保存」就退出时，纠正后的值也要生效，
    // 否则下次启动拿到旧值、而迁移标记已打，开关会「复活」。
    let mut migrated_and_persist = false;

    // 迁移只针对从未保存过新版本设置的旧配置。一旦用户保存过设置就打上标记，
    // 之后 load 不再改写任何字段，用户主动清空的 system_prompt 才能保持为空。
    let migrated = db::kv_get(conn, SETTINGS_MIGRATED_KEY)
        .ok()
        .flatten()
        .map(|v| v == "1")
        .unwrap_or(false);
    if !migrated {
        // 旧版本默认 2048 对思考模型偏小（thinking 也计入输出预算），升级为 4096。
        // 仅在值恰好等于旧默认值时升级，避免覆盖用户主动调整过的配置。
        if settings.max_tokens == 2048 {
            settings.max_tokens = 4096;
        }
        // 旧版本 system_prompt 默认为空、实际由代码里的隐藏 DEFAULT_SYSTEM 兜底，
        // 用户对此不知情。迁移为显式的真实默认值，让用户能在设置界面看到并修改它。
        if settings.system_prompt.trim().is_empty() {
            settings.system_prompt = DEFAULT_SYSTEM_PROMPT.to_string();
        }
    }
    // 独立迁移：空闲卸载出厂默认改为「常驻」。仅针对从未保存过设置的用户；
    // 已保存过设置（有 prompt_migrated_v1 标记）的用户视为显式选择，不覆盖。
    let idle_migrated = db::kv_get(conn, IDLE_KEEP_RESIDENT_KEY)
        .ok()
        .flatten()
        .map(|v| v == "1")
        .unwrap_or(false);
    if !idle_migrated {
        if !migrated {
            settings.idle_timeout_minutes = 0;
            migrated_and_persist = true;
        }
        let _ = db::kv_set(conn, IDLE_KEEP_RESIDENT_KEY, "1");
    }
    // 独立迁移：出厂默认思考由「开启」改为「关闭」（实测思考模型不发 think=false
    // 时首字要 44 秒，关闭后 0.5 秒）。老用户配置里存的是 true，必须一次性纠正，
    // 否则升级后依旧慢。用独立标记确保只执行一次，用户之后想开启仍可自行打开。
    let thinking_migrated = db::kv_get(conn, THINKING_FAST_DEFAULT_KEY)
        .ok()
        .flatten()
        .map(|v| v == "1")
        .unwrap_or(false);
    if !thinking_migrated {
        settings.thinking_enabled = false;
        migrated_and_persist = true;
        let _ = db::kv_set(conn, THINKING_FAST_DEFAULT_KEY, "1");
    }
    // 独立迁移：出厂默认思考由「关闭」改为「开启 + 等级高」。
    // 与上面的快速默认迁移互不干扰：那条早已执行过并打了标记，这里用独立键
    // 只执行一次，之后完全尊重用户选择。
    let thinking_high_migrated = db::kv_get(conn, THINKING_HIGH_DEFAULT_KEY)
        .ok()
        .flatten()
        .map(|v| v == "1")
        .unwrap_or(false);
    if !thinking_high_migrated {
        settings.thinking_enabled = true;
        settings.reasoning_effort = "high".to_string();
        migrated_and_persist = true;
        let _ = db::kv_set(conn, THINKING_HIGH_DEFAULT_KEY, "1");
    }
    // 独立迁移：出厂默认改为「跟随模型」。上一版写入的 high 会强行给所有模型
    // 注入思考参数；改为 auto 后请求里不写思考参数，由模型模板自行决定。
    // 只执行一次，之后用户在设置页选择的档位会被完整尊重。
    let thinking_auto_migrated = db::kv_get(conn, THINKING_AUTO_DEFAULT_KEY)
        .ok()
        .flatten()
        .map(|v| v == "1")
        .unwrap_or(false);
    if !thinking_auto_migrated {
        settings.thinking_enabled = true;
        settings.reasoning_effort = "auto".to_string();
        migrated_and_persist = true;
        let _ = db::kv_set(conn, THINKING_AUTO_DEFAULT_KEY, "1");
    }
    // 独立迁移：API 服务出厂默认关闭。老用户配置里可能存的是 true，一次性纠正。
    // 数据库里的关闭值随下次保存落库；标记确保只改这一次，之后完全尊重用户选择。
    let api_migrated = db::kv_get(conn, API_DEFAULT_OFF_KEY)
        .ok()
        .flatten()
        .map(|v| v == "1")
        .unwrap_or(false);
    if !api_migrated {
        settings.api_enabled = false;
        migrated_and_persist = true;
        let _ = db::kv_set(conn, API_DEFAULT_OFF_KEY, "1");
    }
    if migrated_and_persist {
        if let Ok(value) = serde_json::to_string(&settings) {
            let _ = db::kv_set(conn, SETTINGS_KEY, &value);
        }
    }
    // API Key：数据库里是空的（已外置到系统钥匙串），这里取回真实值。
    // 这样升级后用户不需要重新配置，外部客户端的 Bearer 令牌也保持不变。
    settings.api_key = read_api_key(conn, &settings.api_key);
    settings
}

#[tauri::command]
pub async fn settings_get(state: State<'_, AppState>) -> AppResult<AppSettings> {
    let db = state.db.clone();
    db::call(&db, move |conn| Ok(load(conn))).await
}

/// 数据库维护：回收删除操作留下的空洞，压缩长期会话累积的体积。
/// 返回回收前后的文件字节数。VACUUM 会独占数据库，调用方应在空闲时触发；
/// 日常使用不受影响，SQLite 的 WAL 与自动检查点仍由驱动管理。
#[tauri::command]
pub async fn db_vacuum(state: State<'_, AppState>) -> AppResult<serde_json::Value> {
    let db = state.db.clone();
    let db_path = state.paths.db_path.clone();
    db::call(&db, move |conn| {
        let before = std::fs::metadata(&db_path).map(|m| m.len()).unwrap_or(0);
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM;")
            .map_err(|e| crate::error::AppError::Db(format!("数据库压缩失败：{e}")))?;
        let after = std::fs::metadata(&db_path).map(|m| m.len()).unwrap_or(0);
        Ok(serde_json::json!({
            "beforeBytes": before,
            "afterBytes": after,
            "reclaimedBytes": before.saturating_sub(after),
        }))
    })
    .await
}

/// 设置里 API Key 的凭据作用域与键名。
///
/// 与配置中心 `config_secrets` 共用同一套钥匙串条目，
/// 这样 v13 迁移外置过的 Key 在这里依然读得到。
const API_KEY_SCOPE: &str = "user";
const API_KEY_NAME: &str = "apiKey";

/// 从钥匙串取回 API Key。
///
/// 迁移（v13）把明文外置到系统钥匙串后，`kv['settings'].apiKey` 被清空。
/// 这里在读到空值时回落到钥匙串，保证：
/// - 升级后用户**不需要**重新配置 API Key；
/// - 旧客户端拿到的仍是同一个 Key，无需改动外部配置。
fn read_api_key(conn: &rusqlite::Connection, fallback: &str) -> String {
    if !fallback.trim().is_empty() {
        return fallback.to_string();
    }
    crate::config::secrets::get_secret(conn, API_KEY_SCOPE, API_KEY_NAME).unwrap_or_default()
}

#[tauri::command]
pub async fn settings_set(
    state: State<'_, AppState>,
    settings: AppSettings,
) -> AppResult<AppSettings> {
    let db = state.db.clone();
    // 返回：(上一次 API 配置, 生效后的完整设置)。生效设置可能在闭包内
    // 补全了自动生成的 API Key，必须带回来写进返回值。
    let (previous_api, settings) = db::call(&db, {
        let mut settings = settings;
        move |conn| {
            // 对外 API：开启且 Key 为空时生成一次（之后保持稳定，外部客户端不用改配置）。
            if settings.api_enabled && settings.api_key.trim().is_empty() {
                // 迁移后明文已进钥匙串：优先取回原值，而不是生成新的 ——
                // 否则用户升级应用后外部客户端的 Bearer 令牌会突然失效。
                let existing = crate::config::secrets::get_secret(
                    conn,
                    API_KEY_SCOPE,
                    API_KEY_NAME,
                )
                .unwrap_or_default();
                if existing.trim().is_empty() {
                    settings.api_key = uuid::Uuid::new_v4().simple().to_string();
                } else {
                    settings.api_key = existing;
                }
            }
            let previous = load(conn);
            // API Key 同步到系统钥匙串：数据库里只保留引用，不留明文。
            if !settings.api_key.trim().is_empty() {
                let _ = crate::config::secrets::set_secret(
                    conn,
                    API_KEY_SCOPE,
                    API_KEY_NAME,
                    &settings.api_key,
                );
                // 写库时清空明文，避免密钥同时留在两处。
                settings.api_key = String::new();
            }
            let value = serde_json::to_string(&settings)?;
            db::kv_set(conn, SETTINGS_KEY, &value)?;
            // 用户既然保存了设置，就以存储值为准；打标记关闭一次性迁移，
            // 否则主动清空的 system_prompt 会在下次 load 被回填为默认值。
            db::kv_set(conn, SETTINGS_MIGRATED_KEY, "1")?;
            Ok((
                (
                    previous.api_enabled,
                    previous.api_port,
                    previous.api_key,
                    previous.max_tokens,
                ),
                settings,
            ))
        }
    })
    .await?;

    // API 配置变更（开关/端口/Key）才重启监听；其余设置保存不惊动服务。
    let api_changed = previous_api
        != (
            settings.api_enabled,
            settings.api_port,
            settings.api_key.clone(),
            settings.max_tokens,
        );
    if api_changed || (settings.api_enabled && state.api.running_port() != Some(settings.api_port)) {
        let config = if settings.api_enabled {
            Some(crate::api_server::ApiConfig {
                port: settings.api_port,
                key: settings.api_key.clone(),
                max_tokens: settings.max_tokens,
            })
        } else {
            None
        };
        state.api.apply(state.engine.clone(), config).await?;
    }
    // 同步红叉关闭行为的内存缓存：主线程回调只读原子变量，不再同步抢 DB 锁。
    crate::CLOSE_ACTION_HIDE.store(
        settings.close_action != "quit",
        std::sync::atomic::Ordering::Release,
    );
    // 下载策略即时生效：并发数调整信号量，限速写入全局限速闸门（0 = 不限速）。
    state.downloads.set_concurrency(settings.download_concurrency as usize);
    crate::infra::downloader::set_rate_limit_bps(
        settings.download_rate_limit_kbps as u64 * 1024,
    );
    Ok(settings)
}

/// 查询系统开机自启是否已设置（读真实系统状态，不以设置为准）。
#[tauri::command]
pub async fn autostart_enabled() -> AppResult<bool> {
    crate::infra::autostart::is_enabled()
}

/// 设置开机自启，并把结果同步到应用设置。
#[tauri::command]
pub async fn autostart_set(
    state: State<'_, AppState>,
    enabled: bool,
) -> AppResult<AppSettings> {
    let applied = crate::infra::autostart::set_enabled(enabled)?;
    let db = state.db.clone();
    db::call(&db, move |conn| {
        let mut settings = load(conn);
        settings.launch_at_login = applied;
        let value = serde_json::to_string(&settings)?;
        db::kv_set(conn, SETTINGS_KEY, &value)?;
        db::kv_set(conn, SETTINGS_MIGRATED_KEY, "1")?;
        Ok(settings)
    })
    .await
}

#[tauri::command]
pub async fn onboarding_state(state: State<'_, AppState>) -> AppResult<bool> {
    Ok(state
        .kv("onboarding.done")
        .ok()
        .flatten()
        .map(|v| v == "1")
        .unwrap_or(false))
}

#[tauri::command]
pub async fn onboarding_complete(state: State<'_, AppState>) -> AppResult<()> {
    state.kv_set("onboarding.done", "1")
}

#[tauri::command]
pub async fn boot_state(state: State<'_, AppState>) -> AppResult<BootState> {
    let db = state.db.clone();
    db::call(&db, move |conn| {
        let crash_recovered = db::kv_get(conn, "crash_recovered")?
            .map(|v| v == "1")
            .unwrap_or(false);
        // 崩溃恢复由 SQLite WAL 自动完成，无法可靠区分「本次恢复的消息」与历史消息。
        // 此前返回全库消息总数，会让用户以为恢复了成百上千条，属于误导性数字；
        // 这里固定返回 0，前端改为展示不带数字的真实描述。字段保留以兼容旧前端。
        let recovered_message_count = 0;
        let onboarding_done = db::kv_get(conn, "onboarding.done")?
            .map(|v| v == "1")
            .unwrap_or(false);
        let active_model_id = db::kv_get(conn, "active_model_id")?;
        let open_session_id = db::kv_get(conn, "open_session_id")?;
        let recovered_draft = match &open_session_id {
            Some(id) => db::kv_get(conn, &format!("draft:{id}"))?,
            None => None,
        };
        Ok(BootState {
            crash_recovered,
            recovered_message_count,
            recovered_draft,
            onboarding_done,
            active_model_id,
            open_session_id,
        })
    })
    .await
}

#[tauri::command]
pub async fn crash_recover_ack(state: State<'_, AppState>) -> AppResult<()> {
    state.kv_set("crash_recovered", "0")
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn conn() -> Connection {
        let mut c = Connection::open_in_memory().unwrap();
        c.pragma_update(None, "foreign_keys", "ON").unwrap();
        crate::infra::migrations::run(&mut c).unwrap();
        c
    }

    /// 旧配置（无迁移标记）：空 prompt 应被迁移为可见默认值，max_tokens 2048→4096；
    /// 空闲卸载迁移为「常驻」（0）——旧值 15 是出厂默认而非用户选择。
    #[test]
    fn legacy_settings_are_migrated_once() {
        let c = conn();
        let legacy = AppSettings {
            system_prompt: String::new(),
            max_tokens: 2048,
            idle_timeout_minutes: 15,
            ..Default::default()
        };
        db::kv_set(&c, SETTINGS_KEY, &serde_json::to_string(&legacy).unwrap()).unwrap();

        let loaded = load(&c);
        assert_eq!(loaded.system_prompt, DEFAULT_SYSTEM_PROMPT);
        assert_eq!(loaded.max_tokens, 4096);
        assert_eq!(loaded.idle_timeout_minutes, 0);
        assert_eq!(
            db::kv_get(&c, IDLE_KEEP_RESIDENT_KEY).ok().flatten().as_deref(),
            Some("1"),
            "迁移标记必须落库，避免反复改写"
        );
    }

    /// 迁移后用户不点保存直接重启：纠正后的出厂默认必须仍在，不能「复活」。
    #[test]
    fn migrated_defaults_persist_without_explicit_save() {
        let c = conn();
        let legacy = AppSettings {
            thinking_enabled: false,
            reasoning_effort: "medium".to_string(),
            api_enabled: true,
            idle_timeout_minutes: 15,
            ..Default::default()
        };
        db::kv_set(&c, SETTINGS_KEY, &serde_json::to_string(&legacy).unwrap()).unwrap();
        let first = load(&c);
        assert!(first.thinking_enabled);
        assert_eq!(first.reasoning_effort, "auto");
        assert!(!first.api_enabled);
        assert_eq!(first.idle_timeout_minutes, 0);

        let stored: AppSettings = serde_json::from_str(
            &db::kv_get(&c, SETTINGS_KEY).ok().flatten().unwrap(),
        )
        .unwrap();
        assert!(stored.thinking_enabled, "思考迁移必须落库");
        assert_eq!(stored.reasoning_effort, "auto", "思考等级迁移必须落库");
        assert!(!stored.api_enabled, "API 迁移必须落库");
        assert_eq!(stored.idle_timeout_minutes, 0, "空闲卸载迁移必须落库");
    }

    /// 已保存过设置的用户若显式选了 15 分钟，空闲卸载迁移不得覆盖。
    #[test]
    fn user_saved_idle_timeout_is_preserved() {
        let c = conn();
        let custom = AppSettings {
            idle_timeout_minutes: 15,
            ..Default::default()
        };
        db::kv_set(&c, SETTINGS_KEY, &serde_json::to_string(&custom).unwrap()).unwrap();
        db::kv_set(&c, SETTINGS_MIGRATED_KEY, "1").unwrap();
        assert_eq!(load(&c).idle_timeout_minutes, 15);
    }

    /// 用户已保存过设置并主动选「从不卸载」时，迁移不得覆盖。
    #[test]
    fn explicit_never_unload_is_preserved() {
        let c = conn();
        let custom = AppSettings {
            idle_timeout_minutes: 0,
            ..Default::default()
        };
        db::kv_set(&c, SETTINGS_KEY, &serde_json::to_string(&custom).unwrap()).unwrap();
        db::kv_set(&c, SETTINGS_MIGRATED_KEY, "1").unwrap();
        assert_eq!(load(&c).idle_timeout_minutes, 0);
    }

    /// 用户主动清空 prompt 并保存（有迁移标记）后，load 必须保持为空——
    /// 这是本次回归的核心：切换界面再回到设置页不能被回填默认值。
    #[test]
    fn user_cleared_prompt_stays_empty_after_migration_marker() {
        let c = conn();
        let cleared = AppSettings {
            system_prompt: String::new(),
            max_tokens: 4096,
            ..Default::default()
        };
        db::kv_set(&c, SETTINGS_KEY, &serde_json::to_string(&cleared).unwrap()).unwrap();
        db::kv_set(&c, SETTINGS_MIGRATED_KEY, "1").unwrap();

        let loaded = load(&c);
        assert!(loaded.system_prompt.is_empty(), "用户主动清空的系统提示词不应被回填");
        assert_eq!(loaded.max_tokens, 4096);
    }

    /// 全局默认思考改为「开启 + 等级高」后，老配置须被一次性纠正；
    /// 但用户之后主动关闭 / 改等级必须保留——用独立迁移标记，且只执行一次。
    #[test]
    fn legacy_thinking_off_is_migrated_to_model_default_once() {
        let c = conn();
        let legacy = AppSettings {
            thinking_enabled: false,
            reasoning_effort: "medium".to_string(),
            ..Default::default()
        };
        db::kv_set(&c, SETTINGS_KEY, &serde_json::to_string(&legacy).unwrap()).unwrap();
        // 老用户早已打过 prompt 迁移标记，新迁移必须不受它阻挡。
        db::kv_set(&c, SETTINGS_MIGRATED_KEY, "1").unwrap();

        let first = load(&c);
        assert!(first.thinking_enabled, "首次加载应纠正为默认开启思考");
        assert_eq!(first.reasoning_effort, "auto", "首次加载应纠正为跟随模型默认");

        // 迁移后用户显式关闭并改等级，再次加载不得被改写。
        let opted_out = AppSettings {
            thinking_enabled: false,
            reasoning_effort: "low".to_string(),
            ..Default::default()
        };
        db::kv_set(&c, SETTINGS_KEY, &serde_json::to_string(&opted_out).unwrap()).unwrap();
        let second = load(&c);
        assert!(!second.thinking_enabled, "迁移只执行一次，用户主动关闭须保留");
        assert_eq!(second.reasoning_effort, "low", "迁移只执行一次，用户主动选的等级须保留");
    }

    /// 有迁移标记时，用户自定义的非空 prompt 原样保留。
    #[test]
    fn custom_prompt_preserved_with_marker() {
        let c = conn();
        let custom = AppSettings {
            system_prompt: "只回答是或否".to_string(),
            ..Default::default()
        };
        db::kv_set(&c, SETTINGS_KEY, &serde_json::to_string(&custom).unwrap()).unwrap();
        db::kv_set(&c, SETTINGS_MIGRATED_KEY, "1").unwrap();

        let loaded = load(&c);
        assert_eq!(loaded.system_prompt, "只回答是或否");
    }

    // ===== API Key 与系统钥匙串的双向同步 =====

    /// 钥匙串是**进程外**的全局存储，多个测试并行跑会互相看到对方的条目。
    /// 这把锁把涉及钥匙串的测试串行化，并保证测试开始前状态干净。
    static KEYCHAIN_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// 清掉测试可能残留的钥匙串条目。
    fn clear_test_keychain(c: &Connection) {
        let _ = crate::config::secrets::delete_secret(c, API_KEY_SCOPE, API_KEY_NAME);
    }

    /// 迁移把明文外置到钥匙串后，`load()` 必须能取回同一个 Key。
    ///
    /// 这是「升级后用户不需要重新配置」的关键保证。
    #[test]
    fn api_key_is_read_back_from_keychain_after_migration() {
        let _guard = KEYCHAIN_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let c = conn();
        clear_test_keychain(&c);
        let secret = format!("test-key-{}", std::process::id());
        crate::config::secrets::set_secret(&c, API_KEY_SCOPE, API_KEY_NAME, &secret).unwrap();

        // 数据库里的 settings 不含明文（模拟迁移后的状态）。
        let settings = AppSettings {
            api_key: String::new(),
            api_enabled: true,
            ..Default::default()
        };
        db::kv_set(&c, SETTINGS_KEY, &serde_json::to_string(&settings).unwrap()).unwrap();
        db::kv_set(&c, SETTINGS_MIGRATED_KEY, "1").unwrap();

        let loaded = load(&c);
        assert_eq!(
            loaded.api_key, secret,
            "迁移后必须从钥匙串取回原 Key，用户无需重新配置"
        );

        crate::config::secrets::delete_secret(&c, API_KEY_SCOPE, API_KEY_NAME).unwrap();
    }

    /// 数据库里有明文时优先用明文（兼容迁移前的旧库）。
    #[test]
    fn api_key_in_database_takes_precedence() {
        let _guard = KEYCHAIN_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let c = conn();
        clear_test_keychain(&c);
        let settings = AppSettings {
            api_key: "legacy-plaintext-key".to_string(),
            ..Default::default()
        };
        db::kv_set(&c, SETTINGS_KEY, &serde_json::to_string(&settings).unwrap()).unwrap();
        db::kv_set(&c, SETTINGS_MIGRATED_KEY, "1").unwrap();

        let loaded = load(&c);
        assert_eq!(loaded.api_key, "legacy-plaintext-key");
    }

    /// 钥匙串条目丢失时返回空串而不是报错 —— 旧路径不能因凭据缺失而整体失败。
    ///
    /// 注意与 `secrets::get_secret` 的区别：那里刻意报错（防 API 裸奔），
    /// 这里是兼容层，取不到就当未设置，由调用方按「需要重新生成」处理。
    #[test]
    fn missing_keychain_entry_does_not_break_settings_load() {
        let _guard = KEYCHAIN_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let c = conn();
        clear_test_keychain(&c);
        let settings = AppSettings {
            api_key: String::new(),
            ..Default::default()
        };
        db::kv_set(&c, SETTINGS_KEY, &serde_json::to_string(&settings).unwrap()).unwrap();
        db::kv_set(&c, SETTINGS_MIGRATED_KEY, "1").unwrap();

        let loaded = load(&c);
        assert!(
            loaded.api_key.is_empty(),
            "凭据缺失不应让整个设置加载失败"
        );
    }
}
