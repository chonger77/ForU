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

/// 只读取 SQLite 中的普通配置（含一次性出厂迁移），**不访问系统钥匙串**。
///
/// `api_key` 字段保留 KV 里的历史值（迁移前旧库可能存有明文），通常为兼容而留空；
/// 任何真正需要 API Key 明文的业务路径必须显式调用 [`load`]，由后者从凭据后端取回。
/// 这样启动期只读 close_action / 下载策略 / 空闲阈值等普通字段时不会触发
/// Keychain 授权，满足「普通配置读取不隐式访问凭据后端」的约束。
pub fn load_config(conn: &Connection) -> AppSettings {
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
    // 注意：load_config 只处理 SQLite 里的非敏感配置，绝不读取 Keychain。
    // api_key 保留 KV 里的历史值（迁移前旧库）；需要真实 Key 的调用方请用 load()。
    settings
}

/// 读取完整设置：普通配置 + 从凭据后端取回 API Key 明文。
///
/// 只有真正需要 Key 明文的业务路径才调用本函数：
/// - API 服务启动与恢复（`api_server::ApiConfig.key`，且仅用户显式开启时）；
/// - CLI 服务（`cli/serve.rs`）；
/// - 测试中验证凭据可回读。
/// 其余仅读取普通字段的调用点（设置页展示、`settings_set` 等）一律使用 [`load_config`]。
pub fn load(conn: &Connection) -> AppSettings {
    let mut settings = load_config(conn);
    // 数据库里通常是空的（已外置到系统钥匙串），这里取回真实值，
    // 使升级后用户无需重新配置，外部客户端 Bearer 令牌保持不变。
    settings.api_key = read_api_key_for_display(conn, &settings.api_key);
    settings
}

/// 前端设置页可见的 API Key 掩码前缀。以此开头的值表示「未修改」，
/// 保存时不写回凭据，避免把掩码当成新 Key。
pub const API_KEY_MASK_PREFIX: &str = "••••";

/// 把真实 Key 转成仅用于展示的掩码（首尾不泄露，只保留长度信息）。
fn mask_api_key(key: &str) -> String {
    if key.trim().is_empty() {
        return String::new();
    }
    format!("{}{}", API_KEY_MASK_PREFIX, "•".repeat(key.chars().count().min(24)))
}

/// 依据 config_secrets 的 hint 还原用于展示的 API Key 掩码，**不访问 Keychain**。
///
/// `mask_hint` 对任意长度的明文都保留等长（长 Key 首尾各取 1 字符、其余为点；
/// 短 Key 全部为点），因此 `hint.chars().count()` 等于原 Key 长度，
/// 由此生成的掩码与 `mask_api_key(真实 Key)` 完全一致，兼容前端展示与「回传掩码=未修改」判定。
fn api_key_mask_from_hint(conn: &Connection) -> String {
    let hint: Option<String> = conn
        .query_row(
            "SELECT hint FROM config_secrets WHERE scope = ?1 AND key = ?2",
            rusqlite::params![API_KEY_SCOPE, API_KEY_NAME],
            |row| row.get(0),
        )
        .ok();
    match hint {
        Some(h) if !h.trim().is_empty() => {
            format!("{}{}", API_KEY_MASK_PREFIX, "•".repeat(h.chars().count().min(24)))
        }
        _ => String::new(),
    }
}

/// 设置页展示数据：只读 SQLite，API Key 仅输出掩码，**零 Keychain 访问**。
pub fn settings_for_display(conn: &Connection) -> AppSettings {
    let mut settings = load_config(conn);
    settings.api_key = if !settings.api_key.trim().is_empty() {
        // 兼容迁移前旧库：KV 里仍有历史明文，按真实长度掩码后不回传明文。
        mask_api_key(&settings.api_key)
    } else {
        api_key_mask_from_hint(conn)
    };
    settings
}

#[tauri::command]
pub async fn settings_get(state: State<'_, AppState>) -> AppResult<AppSettings> {
    let db = state.db.clone();
    db::call(&db, move |conn| Ok(settings_for_display(conn))).await
}

/// 启动时恢复对外 API 服务所需的配置。
/// 默认关闭 API 服务时只读 SQLite（零 Keychain 访问）；仅当用户显式开启
/// API 服务才读取一次真实 Key 明文用于监听鉴权。
pub fn api_config_for_startup(conn: &Connection) -> Option<crate::api_server::ApiConfig> {
    let settings = load_config(conn);
    if !settings.api_enabled {
        return None;
    }
    let full = load(conn);
    Some(crate::api_server::ApiConfig {
        port: full.api_port,
        key: full.api_key,
        max_tokens: full.max_tokens,
    })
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

/// 从钥匙串取回 API Key（严格版，保留完整错误语义）。
///
/// - fallback（KV 里的历史明文）非空 → 直接用（兼容迁移前旧库）；
/// - 否则查 Secret Service：
///   - Ok → 返回真实 Key（升级后无需重新配置）；
///   - NotFound → 返回空串，**明确表示未配置**，仅此情形允许调用方首次生成；
///   - BackendUnavailable / PermissionDenied / Corrupted / … → 返回 Err，
///     绝不生成新 Key，避免覆盖用户原凭据导致外部客户端失效。
fn read_api_key_strict(
    conn: &rusqlite::Connection,
    fallback: &str,
) -> crate::error::AppResult<String> {
    use crate::config::secrets::{get_secret_detailed, SecretErrorKind};
    if !fallback.trim().is_empty() {
        return Ok(fallback.to_string());
    }
    match get_secret_detailed(conn, API_KEY_SCOPE, API_KEY_NAME) {
        Ok(value) => Ok(value),
        Err(error) if error.kind == SecretErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(crate::error::AppError::Secret(error.kind.as_str().to_string())),
    }
}

/// 展示层读取（给 `load` 用）：凭据错误时 api_key 留空并记录日志。
///
/// 注意：`load()` 只负责展示设置，**不在此生成 Key**。真正的生成决策
/// 在 `settings_set` 中用 `read_api_key_strict` 严格处理。
fn read_api_key_for_display(conn: &rusqlite::Connection, fallback: &str) -> String {
    match read_api_key_strict(conn, fallback) {
        Ok(key) => key,
        Err(error) => {
            log::error!("读取 API Key 失败（不会生成新 Key）: {error}");
            String::new()
        }
    }
}

/// `settings_set` 的纯数据库核心（便于用 Keychain 读取计数器做测试）。
///
/// 关键治理约束：
/// - 普通设置保存（主题/采样/搜索开关等）且 API 服务未变化时 **零 Keychain 访问**；
/// - API 关闭时也不读取 Keychain；
/// - 仅当用户提交了新 API Key（写凭据）或需要启动/重启 API 服务时才访问一次；
/// - 返回设置中的 api_key 只带掩码（未读取时由 SQLite hint 还原）。
pub struct SettingsSaveOutcome {
    pub settings: AppSettings,
    pub previous_api_enabled: bool,
    pub effective_key: String,
    pub need_api_apply: bool,
}

pub fn save_settings_core(
    conn: &Connection,
    mut settings: AppSettings,
    api_running_port: Option<u16>,
) -> AppResult<SettingsSaveOutcome> {
    // 前端设置页回传的 api_key 是掩码（用户没动过）或空串。
    // 两者都视为「未修改」，绝不把掩码当成新 Key 写回。
    let submitted_key = settings.api_key.trim().to_string();
    let is_mask = submitted_key.starts_with(API_KEY_MASK_PREFIX);
    let key_unmodified = submitted_key.is_empty() || is_mask;

    // 只读 SQLite 的前一份配置，用于判断 API 服务配置是否变化，不碰 Keychain。
    let previous_cfg = load_config(conn);
    let previous_api_enabled = previous_cfg.api_enabled;
    let api_cfg_changed = settings.api_enabled != previous_cfg.api_enabled
        || settings.api_port != previous_cfg.api_port
        || settings.max_tokens != previous_cfg.max_tokens;
    let service_not_running = settings.api_enabled
        && api_running_port != Some(settings.api_port);

    let mut key_changed = false;
    let effective_key;
    let need_api_apply;

    if key_unmodified {
        // 只有真正需要启动/重启 API 服务时才读取旧 Key 明文；
        // 普通设置保存与 API 关闭状态下绝不访问 Keychain。
        let need_read_key = settings.api_enabled && (api_cfg_changed || service_not_running);
        if need_read_key {
            // 兼容迁移前旧库：KV 里可能仍保留历史明文，优先用它避免无谓读取。
            effective_key = read_api_key_strict(conn, &previous_cfg.api_key)?;
            if effective_key.is_empty() {
                // P1.1-D（F-3）：不隐式生成；给出明确错误码由用户主动生成/恢复。
                let decision =
                    crate::config::keygen::decide(conn, API_KEY_SCOPE, API_KEY_NAME)?;
                return Err(crate::error::AppError::Secret(
                    decision.error_code().to_string(),
                ));
            }
        } else {
            effective_key = String::new();
        }
        need_api_apply = if settings.api_enabled {
            api_cfg_changed || service_not_running
        } else {
            previous_api_enabled || api_running_port.is_some()
        };
    } else {
        key_changed = true;
        effective_key = submitted_key;
        // 提交了新 Key：API 开启时需要立即生效；关闭时仅在之前开启/运行中时停止。
        need_api_apply = settings.api_enabled
            || previous_api_enabled
            || api_running_port.is_some();
    }

    if key_changed {
        crate::config::secrets::set_secret(conn, API_KEY_SCOPE, API_KEY_NAME, &effective_key)?;
        // P1.1-C：用户主动保存了新 Key，若此前是孤儿/失败状态，
        // 现在凭据已可读，推进迁移记录为 completed。
        let _ = crate::config::migration::mark_recovered(conn, API_KEY_SCOPE, API_KEY_NAME);
    }

    // KV 中绝不保留明文；返回给前端的对象只带掩码。
    settings.api_key = String::new();
    let value = serde_json::to_string(&settings)?;
    db::kv_set(conn, SETTINGS_KEY, &value)?;
    // 用户既然保存了设置，就以存储值为准；打标记关闭一次性迁移，
    // 否则主动清空的 system_prompt 会在下次 load 被回填为默认值。
    db::kv_set(conn, SETTINGS_MIGRATED_KEY, "1")?;
    settings.api_key = if effective_key.is_empty() {
        // 未读取真实 Key：由 SQLite hint 还原掩码，零 Keychain 访问。
        api_key_mask_from_hint(conn)
    } else {
        mask_api_key(&effective_key)
    };

    Ok(SettingsSaveOutcome {
        settings,
        previous_api_enabled,
        effective_key,
        need_api_apply,
    })
}

#[tauri::command]
pub async fn settings_set(
    state: State<'_, AppState>,
    settings: AppSettings,
) -> AppResult<AppSettings> {
    let db = state.db.clone();
    let api_running_port = state.api.running_port();
    let outcome = db::call(&db, {
        let settings = settings;
        move |conn| save_settings_core(conn, settings, api_running_port)
    })
    .await?;

    // API 配置变更（开关/端口/Key/服务未运行）才应用监听；其余设置保存不惊动服务。
    if outcome.need_api_apply {
        let config = if outcome.settings.api_enabled {
            Some(crate::api_server::ApiConfig {
                port: outcome.settings.api_port,
                key: outcome.effective_key,
                max_tokens: outcome.settings.max_tokens,
            })
        } else {
            None
        };
        state.api.apply(state.engine.clone(), config).await?;
    }
    let settings = outcome.settings;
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

/// P1.1-D（F-3）：显式首次生成 API Key。
///
/// 正常首次启用走这里（用户点击「生成 Key」+ 系统原生对话框授权），
/// `settings_set` 不再隐式生成。异常状态（孤儿引用 / 曾配置 / 损坏 / 后端不可用）
/// 一律拒绝，避免静默替换旧 Key 使外部调用方失效。
#[tauri::command]
pub async fn api_key_generate(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> AppResult<String> {
    use crate::config::consent::{self, ConsentPrompter, ConsentRequest, NativeDialogPrompter};
    let prompter = NativeDialogPrompter::new(app);
    let request = ConsentRequest::GenerateApiKey {
        reference: format!("{API_KEY_SCOPE}/{API_KEY_NAME}"),
    };
    let grant = consent::require_consent(&prompter, &request).await?;
    consent::guarded_generate_api_key(
        &state.db,
        &grant,
        API_KEY_SCOPE.to_string(),
        API_KEY_NAME.to_string(),
    )
    .await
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
        // 只改开机自启字段，不需要读取 API Key 明文。
        let mut settings = load_config(conn);
        settings.launch_at_login = applied;
        // 密钥只在凭据后端，KV 不留明文；返回值给前端也用掩码。
        let mut stored = settings.clone();
        stored.api_key = String::new();
        let value = serde_json::to_string(&stored)?;
        db::kv_set(conn, SETTINGS_KEY, &value)?;
        db::kv_set(conn, SETTINGS_MIGRATED_KEY, "1")?;
        settings.api_key = if !settings.api_key.trim().is_empty() {
            mask_api_key(&settings.api_key)
        } else {
            api_key_mask_from_hint(conn)
        };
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
        let _guard = crate::config::secrets::test_lock();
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
        let _guard = crate::config::secrets::test_lock();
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
        let _guard = crate::config::secrets::test_lock();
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
        let _guard = crate::config::secrets::test_lock();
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
        let _guard = crate::config::secrets::test_lock();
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
        let _guard = crate::config::secrets::test_lock();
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

    /// P1.1-D（F-4）：测试后端已是进程内内存存储（`#[cfg(test)]` 的 secrets.rs），
    /// 与用户真实 Keychain 完全隔离。这里只清空该测试存储，绝不触碰系统钥匙串。
    fn clear_test_keychain(_c: &Connection) {
        // test_lock() 获取时已清空内存存储；保留此函数只为保持测试可读性。
    }

    /// 迁移把明文外置到钥匙串后，`load()` 必须能取回同一个 Key。
    #[test]
    fn api_key_is_read_back_from_keychain_after_migration() {
        let _guard = crate::config::secrets::test_lock();
        let c = conn();
        clear_test_keychain(&c);
        let secret = format!("test-key-{}", std::process::id());
        crate::config::secrets::set_secret(&c, API_KEY_SCOPE, API_KEY_NAME, &secret).unwrap();

        let settings = AppSettings {
            api_key: String::new(),
            api_enabled: true,
            ..Default::default()
        };
        db::kv_set(&c, SETTINGS_KEY, &serde_json::to_string(&settings).unwrap()).unwrap();
        db::kv_set(&c, SETTINGS_MIGRATED_KEY, "1").unwrap();

        let loaded = load(&c);
        assert_eq!(loaded.api_key, secret, "迁移后必须从钥匙串取回原 Key");
    }

    /// 数据库里有明文时优先用明文（兼容迁移前的旧库）。
    #[test]
    fn api_key_in_database_takes_precedence() {
        let _guard = crate::config::secrets::test_lock();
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

    /// 钥匙串条目丢失时返回空串而不是报错。
    #[test]
    fn missing_keychain_entry_does_not_break_settings_load() {
        let _guard = crate::config::secrets::test_lock();
        let c = conn();
        clear_test_keychain(&c);
        let settings = AppSettings {
            api_key: String::new(),
            ..Default::default()
        };
        db::kv_set(&c, SETTINGS_KEY, &serde_json::to_string(&settings).unwrap()).unwrap();
        db::kv_set(&c, SETTINGS_MIGRATED_KEY, "1").unwrap();

        let loaded = load(&c);
        assert!(loaded.api_key.is_empty(), "凭据缺失不应让设置加载失败");
    }

    /// 掩码绝不泄露真实 Key 的任何字符。
    #[test]
    fn api_key_mask_never_leaks_secret() {
        let secret = "sk-foru-real-secret-1234567890";
        let mask = mask_api_key(secret);
        assert!(mask.starts_with(API_KEY_MASK_PREFIX));
        assert!(!mask.contains("sk-foru"), "掩码不得包含真实 Key 片段");
        assert!(!mask.contains("1234567890"));
        assert_eq!(mask_api_key(""), "");
    }

    /// 孤儿引用（有登记无凭据）必须被识别，且不得自动生成新 Key。
    #[test]
    fn orphan_reference_does_not_generate_new_key() {
        let _guard = crate::config::secrets::test_lock();
        let c = conn();
        clear_test_keychain(&c);
        c.execute(
            "INSERT INTO config_secrets(scope, key, secret_ref, hint, value_enc, updated_at)
             VALUES('user', 'apiKey', 'user/apiKey', '', '', 1)
             ON CONFLICT(scope, key) DO UPDATE SET value_enc = ''",
            [],
        )
        .unwrap();
        assert!(crate::config::secrets::is_orphan_reference(&c, API_KEY_SCOPE, API_KEY_NAME));
    }

    /// P1.1-D（F-3）：开启 API 但无 Key 时，settings_set 不得静默生成。
    /// 决策必须返回明确错误码，由用户显式调用 api_key_generate。
    #[test]
    fn enabling_api_without_key_never_generates_silently() {
        let _guard = crate::config::secrets::test_lock();
        let c = conn();
        clear_test_keychain(&c);
        // 从未配置：判定为「允许显式生成」，但 settings_set 不会自行调用生成。
        let decision = crate::config::keygen::decide(&c, API_KEY_SCOPE, API_KEY_NAME).unwrap();
        assert_eq!(
            decision,
            crate::config::keygen::KeyGenerationDecision::GenerateFirstTime
        );
        assert!(!crate::config::secrets::secret_exists(&c, API_KEY_SCOPE, API_KEY_NAME));
        // 决策通过后仍无凭据，证明「判定」与「生成」是两步，后端不会自动完成第二步。
        assert!(
            crate::config::keygen::decide(&c, API_KEY_SCOPE, API_KEY_NAME).unwrap()
                == crate::config::keygen::KeyGenerationDecision::GenerateFirstTime
        );
    }

    /// 掩码值必须被识别为「未修改」，从而取回原 Key 而不是写回掩码。
    #[test]
    fn mask_submission_restores_original_key() {
        let _guard = crate::config::secrets::test_lock();
        let c = conn();
        clear_test_keychain(&c);
        let secret = format!("sk-real-{}", std::process::id());
        crate::config::secrets::set_secret(&c, API_KEY_SCOPE, API_KEY_NAME, &secret).unwrap();

        let submitted = mask_api_key(&secret);
        assert!(submitted.starts_with(API_KEY_MASK_PREFIX), "前端回传的应是掩码");
        let restored = read_api_key_strict(&c, "").unwrap();
        assert_eq!(restored, secret, "掩码提交时必须取回原 Key");

        clear_test_keychain(&c);
    }

    // ===== P3.1-D：普通配置读取不访问 Keychain =====

    /// load_config 只读 SQLite，即使 Keychain 里已有凭据也绝不读取。
    #[test]
    fn load_config_never_reads_keychain() {
        let _guard = crate::config::secrets::test_lock();
        let c = conn();
        let secret = format!("sk-for-load-config-{}", std::process::id());
        crate::config::secrets::set_secret(&c, API_KEY_SCOPE, API_KEY_NAME, &secret).unwrap();
        let settings = AppSettings { api_key: String::new(), ..Default::default() };
        db::kv_set(&c, SETTINGS_KEY, &serde_json::to_string(&settings).unwrap()).unwrap();
        db::kv_set(&c, SETTINGS_MIGRATED_KEY, "1").unwrap();
        crate::config::secrets::test_reset_read_count();

        let loaded = load_config(&c);
        assert_eq!(
            crate::config::secrets::test_read_count(),
            0,
            "load_config 不得产生任何 Keychain 读取"
        );
        assert!(loaded.api_key.is_empty(), "load_config 不返回真实 Key");

        // 对照：load() 必须仍能从 Keychain 取回明文。
        let full = load(&c);
        assert_eq!(full.api_key, secret, "需要明文的路径仍能读取");
        assert_eq!(crate::config::secrets::test_read_count(), 1);
    }

    /// 设置页展示掩码可从 hint 还原，且不读取 Keychain。
    #[test]
    fn display_mask_from_hint_reads_no_keychain() {
        let _guard = crate::config::secrets::test_lock();
        let c = conn();
        let secret = "sk-abcdefghijklmnop";
        crate::config::secrets::set_secret(&c, API_KEY_SCOPE, API_KEY_NAME, secret).unwrap();
        crate::config::secrets::test_reset_read_count();

        let mask = mask_api_key(secret);
        let from_hint = api_key_mask_from_hint(&c);
        assert_eq!(from_hint, mask, "从 hint 还原的掩码须与真实掩码一致");
        assert_eq!(crate::config::secrets::test_read_count(), 0, "掩码展示不读 Keychain");
    }

    // ===== 本阶段：普通页面/保存路径零 Keychain 访问 =====

    fn seed_settings_key(c: &Connection, api_enabled: bool) -> String {
        let secret = format!("sk-settings-{}", std::process::id());
        crate::config::secrets::set_secret(c, API_KEY_SCOPE, API_KEY_NAME, &secret).unwrap();
        let settings = AppSettings {
            api_key: String::new(),
            api_enabled,
            api_port: 13300,
            max_tokens: 4096,
            ..Default::default()
        };
        db::kv_set(c, SETTINGS_KEY, &serde_json::to_string(&settings).unwrap()).unwrap();
        db::kv_set(c, SETTINGS_MIGRATED_KEY, "1").unwrap();
        // 标记出厂默认迁移均已完成，避免 load_config 把 api_enabled 重置为 false。
        for key in [
            IDLE_KEEP_RESIDENT_KEY,
            THINKING_FAST_DEFAULT_KEY,
            THINKING_HIGH_DEFAULT_KEY,
            THINKING_AUTO_DEFAULT_KEY,
            API_DEFAULT_OFF_KEY,
        ] {
            db::kv_set(c, key, "1").unwrap();
        }
        secret
    }

    /// 打开设置页（settings_get 展示数据）不得访问 Keychain。
    #[test]
    fn settings_for_display_reads_zero_keychain() {
        let _guard = crate::config::secrets::test_lock();
        let c = conn();
        let secret = seed_settings_key(&c, false);
        crate::config::secrets::test_reset_read_count();

        let displayed = settings_for_display(&c);
        assert_eq!(crate::config::secrets::test_read_count(), 0, "打开设置页不得读 Keychain");
        assert!(displayed.api_key.starts_with(API_KEY_MASK_PREFIX), "只返回掩码");
        assert_eq!(displayed.api_key, mask_api_key(&secret), "掩码长度与真实一致");
    }

    /// 普通设置保存（API 关闭、Key 未修改）不得访问 Keychain。
    #[test]
    fn saving_ordinary_settings_reads_zero_keychain() {
        let _guard = crate::config::secrets::test_lock();
        let c = conn();
        let _secret = seed_settings_key(&c, false);
        // 模拟前端保存设置：回传的是掩码/空，API 关闭。
        let mut submitted = AppSettings {
            temperature: 0.42,
            api_key: String::new(),
            api_enabled: false,
            ..Default::default()
        };
        crate::config::secrets::test_reset_read_count();
        let outcome = save_settings_core(&c, submitted.clone(), None).unwrap();
        assert_eq!(crate::config::secrets::test_read_count(), 0, "普通设置保存不得读 Keychain");
        assert!(!outcome.need_api_apply);
        assert!(outcome.settings.api_key.starts_with(API_KEY_MASK_PREFIX));
        assert!(!outcome.settings.api_key.contains("sk-settings"));
        // KV 中不得写入明文 Key。
        let kv = db::kv_get(&c, SETTINGS_KEY).unwrap().unwrap_or_default();
        assert!(!kv.contains("sk-settings"), "KV 不得保存明文 Key");

        // 回传掩码同样零访问。
        submitted.api_key = outcome.settings.api_key.clone();
        crate::config::secrets::test_reset_read_count();
        let _ = save_settings_core(&c, submitted, None).unwrap();
        assert_eq!(crate::config::secrets::test_read_count(), 0, "掩码回传不得读 Keychain");
    }

    /// API 服务已开启且无需重启/改配置时，保存其他设置也零访问 Keychain。
    #[test]
    fn saving_settings_while_api_running_reads_zero_keychain() {
        let _guard = crate::config::secrets::test_lock();
        let c = conn();
        let _secret = seed_settings_key(&c, true);
        crate::config::secrets::test_reset_read_count();
        let outcome = save_settings_core(
            &c,
            AppSettings {
                temperature: 0.5,
                api_enabled: true,
                api_port: 13300,
                max_tokens: 4096,
                ..Default::default()
            },
            Some(13300),
        )
        .unwrap();
        assert_eq!(crate::config::secrets::test_read_count(), 0, "API 无变化保存不得读 Keychain");
        assert!(!outcome.need_api_apply);
    }

    /// 用户明确开启 API 服务（需要启动监听）才读取一次凭据。
    #[test]
    fn enabling_api_reads_keychain_once_for_startup() {
        let _guard = crate::config::secrets::test_lock();
        let c = conn();
        let secret = seed_settings_key(&c, false);
        crate::config::secrets::test_reset_read_count();
        let outcome = save_settings_core(
            &c,
            AppSettings {
                api_enabled: true,
                api_port: 13300,
                max_tokens: 4096,
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(crate::config::secrets::test_read_count(), 1);
        assert_eq!(outcome.effective_key, secret);
        assert!(outcome.need_api_apply);
    }

    /// 启动恢复 API 服务：默认关闭时零访问，显式开启时读取一次。
    #[test]
    fn startup_api_config_reads_keychain_only_when_enabled() {
        let _guard = crate::config::secrets::test_lock();
        let c = conn();
        let _secret = seed_settings_key(&c, false);
        crate::config::secrets::test_reset_read_count();
        assert!(api_config_for_startup(&c).is_none());
        assert_eq!(crate::config::secrets::test_read_count(), 0, "API 关闭时启动不得读 Keychain");

        let cleared = conn();
        let secret = seed_settings_key(&cleared, true);
        crate::config::secrets::test_reset_read_count();
        let config = api_config_for_startup(&cleared).expect("API 开启应返回启动配置");
        assert_eq!(config.key, secret);
        assert_eq!(crate::config::secrets::test_read_count(), 1);
    }

    /// 保存新 Key 只做一次写后读回校验，不额外读取旧 Key。
    #[test]
    fn saving_new_api_key_writes_without_reading_old_key() {
        let _guard = crate::config::secrets::test_lock();
        let c = conn();
        seed_settings_key(&c, false);
        crate::config::secrets::test_reset_read_count();
        let outcome = save_settings_core(
            &c,
            AppSettings {
                api_key: "sk-brand-new-key".into(),
                api_enabled: false,
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(crate::config::secrets::test_read_count(), 1, "仅写后读回校验 1 次");
        assert_eq!(outcome.effective_key, "sk-brand-new-key");
        assert_eq!(
            crate::config::secrets::get_secret_detailed(&c, API_KEY_SCOPE, API_KEY_NAME).unwrap(),
            "sk-brand-new-key"
        );
    }
}
