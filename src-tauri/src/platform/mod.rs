//! 硬件探测与 §8 内存预算公式实现。

use serde::{Deserialize, Serialize};
use sysinfo::System;

use crate::constants::{
    DEFAULT_CTX, EST_HEAD_DIM, EST_LAYERS, KV_BYTES_PER_ELEM, MEM_BUDGET_MIB, RECOMMEND_TIERS_GB,
    WEIGHT_OVERHEAD,
};
use crate::types::FitAssessment;

/// llama.cpp 上下文档位候选（从高到低尝试）。
pub const CTX_TIERS: [u64; 4] = [32768, 16384, 8192, 4096];
/// llama-server 启动参数已把 KV 量化为 q8_0（每元素 1 字节，f16 的一半）。
pub const KV_Q8_FACTOR: f64 = 0.5;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HardwareProfile {
    pub arch: String,
    pub os_name: String,
    pub os_version: String,
    pub cpu_brand: String,
    pub cpu_cores: usize,
    pub total_memory_bytes: u64,
    pub available_memory_bytes: u64,
    pub other_apps_bytes: u64,
    pub usable_memory_bytes: u64,
    pub recommended_tier_gb: f64,
    pub apple_silicon: bool,
    pub throughput_ratio: f64,
    pub mem_budget_mib: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HwInfo {
    #[serde(flatten)]
    pub profile: HardwareProfile,
    pub default_ctx: u64,
    pub estimated_kv_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "decision", content = "detail", rename_all = "camelCase")]
pub enum LoadDecision {
    Allow { headroom_bytes: u64 },
    Reject { reason: String, required_bytes: u64, usable_bytes: u64 },
}

/// 权重加载方式。mmap / lazy 模式下权重文件按需从磁盘换页，不要求整份模型
/// 常驻物理内存；`none` / `mlock` 则必须把权重全部读入内存。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WeightMode {
    #[default]
    Resident,
    Paged,
}

/// mmap 模式下，除 KV 缓存外仍需在内存中的运行时/激活预算。
const PAGED_RUNTIME_RESERVE: u64 = 2 * 1024 * 1024 * 1024;

/// 可以用于 KV 缓存的内存预算。
fn kv_budget(weight_bytes: u64, usable_bytes: u64, mode: WeightMode) -> u64 {
    match mode {
        WeightMode::Resident => {
            let weight_req = (weight_bytes as f64 * WEIGHT_OVERHEAD).ceil() as u64;
            usable_bytes.saturating_sub(weight_req)
        }
        // 权重按页换入换出，预算只留给用户明确分配的 KV；留 20% 给激活与系统抖动。
        WeightMode::Paged => (usable_bytes as f64 * 0.8) as u64,
    }
}

fn round_gib(bytes: u64) -> f64 {
    (bytes as f64 / 1024.0 / 1024.0 / 1024.0 * 10.0).round() / 10.0
}

/// 由可用内存推导推荐档位（GB）。
fn recommend_tier(usable_bytes: u64) -> f64 {
    let tier_bytes = usable_bytes as f64 * 0.8;
    let mut recommended = RECOMMEND_TIERS_GB[0];
    for tier in RECOMMEND_TIERS_GB {
        if tier_bytes >= tier * 1024.0 * 1024.0 * 1024.0 {
            recommended = tier;
        }
    }
    recommended
}

/// 由物理总量与系统报告的可用量推导预算口径。
///
/// 关键：macOS / Linux 的 `available_memory()` 已经扣除系统保留与不可回收页，
/// 因此不能再叠加固定 4 GiB「系统预留」——那会把同一部分内存扣两次，
/// 使可用预算凭空少 4 GiB，直接导致 16 GiB 机器上 7B 模型被误判为内存不足。
/// 这里只扣除本 App 常驻预算 `MEM_BUDGET_MIB`。
fn memory_budget(total: u64, available: u64) -> (u64, u64) {
    let other_apps = total.saturating_sub(available).min(total);
    let usable = available.saturating_sub(MEM_BUDGET_MIB * 1024 * 1024);
    (other_apps, usable)
}

pub fn probe() -> HardwareProfile {
    let mut sys = System::new();
    sys.refresh_memory();
    sys.refresh_cpu_all();

    let total = sys.total_memory();
    let available = sys.available_memory();
    let (other_apps, usable) = memory_budget(total, available);

    let arch = std::env::consts::ARCH.to_string();
    let cpu_brand = sys
        .cpus()
        .first()
        .map(|c| c.brand().trim().to_string())
        .unwrap_or_else(|| "Unknown CPU".to_string());

    HardwareProfile {
        arch: arch.clone(),
        os_name: System::name().unwrap_or_else(|| "macOS".to_string()),
        os_version: System::os_version().unwrap_or_default(),
        cpu_brand,
        cpu_cores: sys.cpus().len().max(1),
        total_memory_bytes: total,
        available_memory_bytes: available,
        other_apps_bytes: other_apps,
        usable_memory_bytes: usable,
        recommended_tier_gb: recommend_tier(usable),
        apple_silicon: arch == "aarch64" && cfg!(target_os = "macos"),
        throughput_ratio: crate::constants::THROUGHPUT_RATIO,
        mem_budget_mib: MEM_BUDGET_MIB,
    }
}

/// 加载模型前实时刷新内存口径。
///
/// `probe()` 只在启动时跑一次；用户可能随后关闭其它 App 释放内存，
/// 或先通过 Ollama 加载过模型占用了内存。加载本地模型前调用本函数重算，
/// 避免用过时的启动快照做判断。慢变字段（架构/CPU）沿用原快照。
pub fn refresh_available(profile: &HardwareProfile) -> HardwareProfile {
    let mut sys = System::new();
    sys.refresh_memory();
    let total = sys.total_memory();
    let available = sys.available_memory();
    let (other_apps, usable) = memory_budget(total, available);

    let mut refreshed = profile.clone();
    refreshed.total_memory_bytes = total;
    refreshed.available_memory_bytes = available;
    refreshed.other_apps_bytes = other_apps;
    refreshed.usable_memory_bytes = usable;
    refreshed.recommended_tier_gb = recommend_tier(usable);
    refreshed
}

pub fn info(profile: &HardwareProfile) -> HwInfo {
    HwInfo {
        profile: profile.clone(),
        default_ctx: DEFAULT_CTX,
        estimated_kv_bytes: estimate_kv_bytes(),
    }
}

/// 无模型元数据时的 KV 缓存估算：ctx × layers × head_dim × 2 × 2B。
pub fn estimate_kv_bytes() -> u64 {
    DEFAULT_CTX * EST_LAYERS * EST_HEAD_DIM * KV_BYTES_PER_ELEM * 2
}

/// 指定上下文长度下的 KV 字节估算（q8_0 口径，与 llama_perf_args 一致）。
pub fn estimate_kv_bytes_at(ctx: u64) -> u64 {
    (ctx as f64 * (EST_LAYERS * EST_HEAD_DIM * KV_BYTES_PER_ELEM * 2) as f64 * KV_Q8_FACTOR)
        .ceil() as u64
}

/// 按权重与实时可用内存选择 llama.cpp 上下文档位。
///
/// 规则：选「权重×1.3 + KV(ctx) 仍在可用预算内」的最高档，让小模型在大内存
/// 机器上白拿 32k 上下文，而 14B 级权重在 16GB 机器上自动落到 8192。
/// 所有档位都放不下时回退 DEFAULT_CTX：此时瓶颈是权重本身，再降 ctx 也救不了，
/// 保持与旧行为一致，交由 macOS 统一内存按需换页兜底。
pub fn choose_ctx_tier(weight_bytes: u64, usable_bytes: u64) -> u64 {
    choose_ctx_tier_with_mode(weight_bytes, usable_bytes, WeightMode::Resident)
}

/// 与 `choose_ctx_tier` 相同，但按权重加载方式选择预算口径。
/// mmap 页面不计入常驻预算，因此大模型在 16 GiB 机器上也能拿到 8K/16K 窗口，
/// 而不是被权重×1.3 挤压到 512 tokens。
pub fn choose_ctx_tier_with_mode(weight_bytes: u64, usable_bytes: u64, mode: WeightMode) -> u64 {
    let budget = kv_budget(weight_bytes, usable_bytes, mode);
    for tier in CTX_TIERS {
        if budget > 0 && estimate_kv_bytes_at(tier) <= budget {
            return tier;
        }
    }
    DEFAULT_CTX
}

/// OOM 重试降档：ctx 减半，下限 4096。llama-server 因大 ctx 内存不足崩溃时，
/// 下一轮重试用更小的档位恢复，而不是同样的参数原地反复崩溃。
pub fn downgrade_ctx(ctx: u64) -> u64 {
    (ctx / 2).max(4096)
}

/// 按真实 KV 形状把请求窗口压回内存预算内：
/// 预算 = 可用内存 − 权重×1.3，窗口向下取 2 的幂、下限 512。
/// 用户手填超大窗口（如 12B 模型填 262K）时，KV 会吃掉十几 GB 统一内存，
/// 加载期换页风暴能把几十秒的加载拖成几分钟——这里提前封顶。
pub fn cap_ctx_by_kv_budget(
    requested: u64,
    kv_bytes_per_token: u64,
    weight_bytes: u64,
    usable_bytes: u64,
) -> u64 {
    cap_ctx_by_kv_budget_with_mode(
        requested,
        kv_bytes_per_token,
        weight_bytes,
        usable_bytes,
        WeightMode::Resident,
    )
}

/// `cap_ctx_by_kv_budget` 的可换页版本：mmap 权重不占 KV 预算。
pub fn cap_ctx_by_kv_budget_with_mode(
    requested: u64,
    kv_bytes_per_token: u64,
    weight_bytes: u64,
    usable_bytes: u64,
    mode: WeightMode,
) -> u64 {
    if kv_bytes_per_token == 0 || requested == 0 {
        return requested;
    }
    let budget = kv_budget(weight_bytes, usable_bytes, mode);
    let max_ctx = budget / kv_bytes_per_token;
    if max_ctx >= requested {
        return requested;
    }
    let mut cap = 512u64;
    while cap.saturating_mul(2) <= max_ctx {
        cap *= 2;
    }
    cap.min(requested).max(512)
}

/// 模型权重所需内存 = 权重 × 1.3 + KV 缓存。
pub fn required_bytes(weight_bytes: u64, kv_bytes: u64) -> u64 {
    (weight_bytes as f64 * WEIGHT_OVERHEAD).ceil() as u64 + kv_bytes
}

/// 判断是否允许加载模型。
///
/// `required_bytes` 是保守估算（量化模型文件大小已含量化收益，×1.3 偏高），
/// 且 macOS 统一内存会按需换入换出。因此只有「连物理内存都放不下」才真正拒绝；
/// 可用内存暂时紧张时不硬拦截——真实的 OOM 由引擎给出明确错误，
/// 好过用不准确的预估值误杀本可运行的模型（如 16 GiB 上加载 7B）。
pub fn evaluate_load(profile: &HardwareProfile, weight_bytes: u64, kv_bytes: u64) -> LoadDecision {
    evaluate_load_with_mode(profile, weight_bytes, kv_bytes, WeightMode::Resident)
}

/// 按权重加载方式判定是否允许加载。
///
/// 驻留模式（none / mlock）：权重必须完整进入内存，沿用「权重×1.3 + KV」严格口径。
/// 换页模式（auto / mmap / mmap+mlock / dio）：权重由 mmap 按需读入，物理内存只需
/// 装得下 KV 与运行时；这正是其它壳子能在 16 GiB 机器上加载 20+ GiB 模型的原因。
/// 超量换页会变慢，但不应该在加载前就被误杀。
pub fn evaluate_load_with_mode(
    profile: &HardwareProfile,
    weight_bytes: u64,
    kv_bytes: u64,
    mode: WeightMode,
) -> LoadDecision {
    let required = required_bytes(weight_bytes, kv_bytes);
    let physical = profile.total_memory_bytes;
    let (resident, message) = match mode {
        WeightMode::Resident => (
            required,
            format!(
                "内存不足：模型约需 {}，超过本机物理内存 {}。请改用量化更小的模型。",
                human_gb(required),
                human_gb(physical)
            ),
        ),
        WeightMode::Paged => {
            let resident = kv_bytes.saturating_add(PAGED_RUNTIME_RESERVE);
            (
                resident,
                format!(
                    "内存不足：KV 缓存与运行时约需 {}，超过本机物理内存 {}。请调小上下文窗口。",
                    human_gb(resident),
                    human_gb(physical)
                ),
            )
        }
    };
    if physical > 0 && resident > physical {
        LoadDecision::Reject {
            reason: message,
            required_bytes: required,
            usable_bytes: profile.usable_memory_bytes,
        }
    } else {
        LoadDecision::Allow {
            headroom_bytes: physical.saturating_sub(resident),
        }
    }
}

/// 解析阶段给用户的「运行难度」预估（类似 LM Studio 的 Fits / Tight / Won't fit）。
///
/// 与 `evaluate_load` 共用 `required_bytes` 口径（权重×1.3 + 默认上下文 KV）。
///
/// 分级基准取物理内存（与 LM Studio 一致）：用户会为加载模型腾出内存，
/// 用「此刻可用量」会把 16 GiB 上的 7B 误报成吃紧。当前可用内存只在明细里
/// 追加一句提醒，不改变等级。
///
/// 只用于解析界面展示，不参与加载准入（后者由 `evaluate_load` 决定）。
pub fn assess_fit(weight_bytes: u64, profile: &HardwareProfile) -> FitAssessment {
    if weight_bytes == 0 {
        return FitAssessment {
            level: "unknown".into(),
            label: "大小未知".into(),
            detail: "模型平台未提供文件体积，无法估算运行难度。".into(),
            required_bytes: 0,
            weight_bytes: 0,
        };
    }

    let required = required_bytes(weight_bytes, estimate_kv_bytes());
    let physical = profile.total_memory_bytes;
    let usable = profile.usable_memory_bytes;
    let req = human_gb(required);

    let (level, label, detail) = if physical == 0 {
        // 物理内存探测不到时退化为按可用量粗判，避免误报成无法加载。
        if usable > 0 && required > (usable as f64 * 0.85) as u64 {
            (
                "tight",
                "运行吃紧",
                format!("模型约需 {req}，接近当前可用内存 {}。", human_gb(usable)),
            )
        } else {
            ("comfortable", "可以运行", format!("模型约需 {req}。"))
        }
    } else if required > physical {
        (
            "impossible",
            "难以运行",
            format!(
                "模型约需 {req} 内存，超过本机物理内存 {}。可在「设置 → 模型 → 引擎高级参数」启用 mmap/lazy 按需加载后尝试；仍放不下时建议换更小的量化（如 Q4 / Q3）。",
                human_gb(physical)
            ),
        )
    } else if required > (physical as f64 * 0.65) as u64 {
        (
            "tight",
            "运行吃紧",
            format!(
                "模型约需 {req}，本机物理内存 {}，余量较小；运行时可能卡顿，建议关闭其它占内存的程序或换更小的量化。",
                human_gb(physical)
            ),
        )
    } else if required > (physical as f64 * 0.35) as u64 {
        (
            "comfortable",
            "可以运行",
            format!(
                "模型约需 {req}，本机物理内存 {}，能正常加载并保留一定余量。",
                human_gb(physical)
            ),
        )
    } else {
        (
            "easy",
            "轻松运行",
            format!(
                "模型约需 {req}，本机物理内存 {}，余量充足，可开较大上下文。",
                human_gb(physical)
            ),
        )
    };

    let mut detail = detail;
    if level != "impossible" && usable > 0 && required > usable {
        detail = format!(
            "{detail} 当前可用仅 {}，加载前建议关闭其它占内存的程序。",
            human_gb(usable)
        );
    }
    if level != "impossible" {
        detail = format!("{detail}（按默认 8K 上下文估算，长上下文或多模态图片会额外占内存）");
    }

    FitAssessment {
        level: level.into(),
        label: label.into(),
        detail,
        required_bytes: required,
        weight_bytes,
    }
}

pub fn human_gb(bytes: u64) -> String {
    let gb = round_gib(bytes);
    if gb >= 1.0 {
        format!("{gb:.1} GB")
    } else {
        format!("{:.0} MB", bytes as f64 / 1024.0 / 1024.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1024 * 1024 * 1024;

    fn profile(total_gb: f64, available_gb: f64) -> HardwareProfile {
        HardwareProfile {
            arch: "aarch64".into(),
            os_name: "macOS".into(),
            os_version: "15.0".into(),
            cpu_brand: "Apple M1".into(),
            cpu_cores: 8,
            total_memory_bytes: (total_gb * GIB as f64) as u64,
            available_memory_bytes: (available_gb * GIB as f64) as u64,
            other_apps_bytes: 0,
            usable_memory_bytes: 0,
            recommended_tier_gb: 0.0,
            apple_silicon: true,
            throughput_ratio: 1.0,
            mem_budget_mib: MEM_BUDGET_MIB,
        }
    }

    #[test]
    fn usable_does_not_double_deduct_system_reserve() {
        // 16 GiB 机器、系统报告可用 9.3 GiB。旧公式 (total - 4GiB - 220MiB -
        // (total - available)) 会得到 ~5.1 GiB，凭空少 4 GiB 并误杀 7B。
        let total = 16 * GIB;
        let available = (9.3 * GIB as f64) as u64;
        let (other_apps, usable) = memory_budget(total, available);
        assert_eq!(other_apps, total - available);
        assert_eq!(usable, available - MEM_BUDGET_MIB * 1024 * 1024);
        assert!(usable > 9 * GIB, "usable = {} bytes", usable);
        assert!(usable < available);
    }

    #[test]
    fn usable_clamps_when_available_below_budget() {
        let (_, usable) = memory_budget(8 * GIB, 100 * 1024 * 1024);
        assert_eq!(usable, 0);
    }

    #[test]
    fn required_bytes_applies_overhead_and_kv() {
        let weight = (4.8 * GIB as f64) as u64;
        let required = required_bytes(weight, 150 * 1024 * 1024);
        // 4.8GiB * 1.3 = 6.24GiB，再 + 150MiB ≈ 6.4GiB。
        assert!(required > (6.3 * GIB as f64) as u64);
        assert!(required < (6.5 * GIB as f64) as u64);
    }

    #[test]
    fn allow_when_required_fits_physical_even_if_usable_lower() {
        // 用户的真实场景：16 GiB 机器，启动快照 usable 只有 5.1 GiB，
        // 7B 需求约 6.4 GiB —— 旧逻辑拒绝，新逻辑应放行。
        let p = profile(16.0, 5.1);
        match evaluate_load(&p, (4.8 * GIB as f64) as u64, estimate_kv_bytes()) {
            LoadDecision::Allow { headroom_bytes } => assert!(headroom_bytes > 0),
            LoadDecision::Reject { .. } => panic!("7B on 16GiB should be allowed"),
        }
    }

    #[test]
    fn reject_only_when_required_exceeds_physical() {
        // 4 GiB 机器要塞 6.4 GiB 模型：物理内存放不下，必须拒绝。
        let p = profile(4.0, 3.5);
        match evaluate_load(&p, (4.8 * GIB as f64) as u64, estimate_kv_bytes()) {
            LoadDecision::Reject { reason, required_bytes, .. } => {
                assert!(reason.contains("物理内存"), "reason = {}", reason);
                assert!(required_bytes > p.total_memory_bytes);
            }
            LoadDecision::Allow { .. } => panic!("oversized model should be rejected"),
        }
    }

    #[test]
    fn paged_weights_are_allowed_beyond_physical_memory() {
        // 用户的真实场景：16 GiB 机器加载约 23 GiB 的分片模型。驻留模式必须拒绝，
        // mmap 模式只要求 KV + 运行时放得下，应该放行。
        let p = profile(16.0, 9.0);
        let weight = (23 * GIB) as u64;
        let kv = (600 * 1024 * 1024) as u64;
        match evaluate_load_with_mode(&p, weight, kv, WeightMode::Resident) {
            LoadDecision::Reject { .. } => {}
            LoadDecision::Allow { .. } => panic!("resident mode must reject oversized weights"),
        }
        match evaluate_load_with_mode(&p, weight, kv, WeightMode::Paged) {
            LoadDecision::Allow { headroom_bytes } => assert!(headroom_bytes > 0),
            LoadDecision::Reject { reason, .. } => panic!("mmap mode should allow: {reason}"),
        }
    }

    #[test]
    fn paged_mode_keeps_large_context_budget() {
        // 23 GiB 权重在 16 GiB 机器上，驻留模式的 KV 预算被权重吃光（降到 512），
        // mmap 模式仍应保留足够窗口。
        let weight = (23 * GIB) as u64;
        let usable = (9.0 * GIB as f64) as u64;
        let per_token = 512 * 1024;
        let resident = cap_ctx_by_kv_budget_with_mode(
            32768, per_token, weight, usable, WeightMode::Resident,
        );
        let paged = cap_ctx_by_kv_budget_with_mode(
            32768, per_token, weight, usable, WeightMode::Paged,
        );
        assert_eq!(resident, 512);
        assert!(paged >= 8192, "paged ctx = {paged}");
    }

    #[test]
    fn refresh_keeps_slow_fields_and_updates_memory() {
        let p = profile(16.0, 1.0);
        let refreshed = refresh_available(&p);
        assert_eq!(refreshed.arch, p.arch);
        assert_eq!(refreshed.cpu_brand, p.cpu_brand);
        assert!(refreshed.available_memory_bytes > 0);
        assert_eq!(
            refreshed.usable_memory_bytes,
            refreshed
                .available_memory_bytes
                .saturating_sub(MEM_BUDGET_MIB * 1024 * 1024)
        );
        assert!(RECOMMEND_TIERS_GB.contains(&refreshed.recommended_tier_gb));
    }

    #[test]
    fn recommend_tier_uses_usable_with_headroom() {
        // 可用 10 GiB × 0.8 = 8 GiB → 命中 4.7 档，达不到 8.5 档。
        assert_eq!(recommend_tier((10.0 * GIB as f64) as u64), 4.7);
        // 可用 12 GiB × 0.8 = 9.6 GiB → 命中 8.5 档。
        assert_eq!(recommend_tier((12.0 * GIB as f64) as u64), 8.5);
    }

    #[test]
    fn choose_ctx_tier_prefers_highest_fitting_tier() {
        // 16GB 机器 9B Q4（~5.5GB）：权重 7.15GB + 32k KV ≈ 0.3GB（q8_0）→ 32768。
        let weight = (5.5 * GIB as f64) as u64;
        let usable = (10.0 * GIB as f64) as u64;
        assert_eq!(choose_ctx_tier(weight, usable), 32768);
    }

    #[test]
    fn choose_ctx_tier_drops_when_weights_dominate() {
        // 14B Q4（~8.5GB）在 16GB 机器：权重×1.3 = 11.05GB 已超可用预算，
        // 任何档位都放不下 → 回退默认 8192，不硬撑。
        let weight = (8.5 * GIB as f64) as u64;
        let usable = (10.0 * GIB as f64) as u64;
        assert_eq!(choose_ctx_tier(weight, usable), DEFAULT_CTX);
    }

    #[test]
    fn choose_ctx_tier_mid_tiers_for_medium_models() {
        // 3.8B Q4（~2.4GB）在可用 5GB：权重 3.12GB + 32k KV 0.3GB ≤ 5 → 32768。
        let weight = (2.4 * GIB as f64) as u64;
        assert_eq!(choose_ctx_tier(weight, (5.0 * GIB as f64) as u64), 32768);
        // 可用压到 3.3GB：32k 需 3.42GB 放不下，16k 需 3.27GB 仍可以 → 16384。
        assert_eq!(choose_ctx_tier(weight, (3.3 * GIB as f64) as u64), 16384);
    }

    #[test]
    fn choose_ctx_tier_handles_zero_inputs() {
        // 未知大小/未知可用内存时保守回退，不 panic。
        assert_eq!(choose_ctx_tier(0, 0), DEFAULT_CTX);
        assert_eq!(choose_ctx_tier((2.0 * GIB as f64) as u64, 0), DEFAULT_CTX);
    }

    #[test]
    fn cap_ctx_by_kv_budget_clamps_oversized_windows() {
        // 复现用户场景：12GB 权重、KV 96KB/token（48层×8头×128维×2），可用 18GB。
        // 预算 = 18G − 15.6G = 2.4G → 最多 ~26K token → 2 的幂封顶 16384。
        let kv_per_token = 48 * 8 * 128 * 2;
        let weight = (12.0 * GIB as f64) as u64;
        let usable = (18.0 * GIB as f64) as u64;
        assert_eq!(cap_ctx_by_kv_budget(262144, kv_per_token, weight, usable), 16384);
        // 预算充裕时不动用户窗口。
        assert_eq!(cap_ctx_by_kv_budget(32768, kv_per_token, weight, (40.0 * GIB as f64) as u64), 32768);
        // 权重本身就超预算：压到下限 512，而不是 0。
        assert_eq!(cap_ctx_by_kv_budget(262144, kv_per_token, weight, (14.0 * GIB as f64) as u64), 512);
        // 未知 KV 形状（0）原样放行，交给旧估算。
        assert_eq!(cap_ctx_by_kv_budget(262144, 0, weight, usable), 262144);
    }

    #[test]
    fn downgrade_ctx_halves_with_floor() {
        assert_eq!(downgrade_ctx(32768), 16384);
        assert_eq!(downgrade_ctx(16384), 8192);
        assert_eq!(downgrade_ctx(8192), 4096);
        assert_eq!(downgrade_ctx(4096), 4096, "下限保护，不为 0");
    }

    #[test]
    fn estimate_kv_bytes_at_scales_with_ctx_and_q8() {
        // q8_0 口径是 f16 估算的一半：32k ≈ 32768×36×128×2×2×0.5 ≈ 0.29GB。
        let kv = estimate_kv_bytes_at(32768);
        assert!(kv > 250 * 1024 * 1024 && kv < 350 * 1024 * 1024, "kv = {kv}");
        assert_eq!(estimate_kv_bytes_at(8192), estimate_kv_bytes() / 2);
    }

    fn with_usable(mut p: HardwareProfile, usable_gb: f64) -> HardwareProfile {
        p.usable_memory_bytes = (usable_gb * GIB as f64) as u64;
        p
    }

    #[test]
    fn assess_fit_grades_by_physical_memory() {
        // 16 GiB 机器、当前可用 9 GiB。
        let p = with_usable(profile(16.0, 9.0), 9.0);

        // 3B 级小模型（权重 ~2GB → 需求 ~2.7GB）：轻松。
        assert_eq!(assess_fit((2.0 * GIB as f64) as u64, &p).level, "easy");
        // 7B Q4（~4.8GB → 需求 ~6.4GB，占物理 40%）：可以运行。
        assert_eq!(assess_fit((4.8 * GIB as f64) as u64, &p).level, "comfortable");
        // 14B Q4（~8.5GB → 需求 ~11.2GB，占物理 70%）：吃紧。
        assert_eq!(assess_fit((8.5 * GIB as f64) as u64, &p).level, "tight");
        // 超过物理内存：难以运行。
        assert_eq!(assess_fit((20.0 * GIB as f64) as u64, &p).level, "impossible");
    }

    #[test]
    fn assess_fit_without_size_is_unknown() {
        let p = with_usable(profile(16.0, 9.0), 9.0);
        let fit = assess_fit(0, &p);
        assert_eq!(fit.level, "unknown");
        assert_eq!(fit.required_bytes, 0);
        assert!(fit.detail.contains("未提供"));
    }

    #[test]
    fn assess_fit_low_available_only_adds_hint() {
        // 物理 16 GiB，但此刻只剩 3 GiB 可用（开着 IDE / 浏览器）。
        // 等级仍按物理内存判为轻松，只在明细里提示先释放内存。
        let p = with_usable(profile(16.0, 9.0), 3.0);
        // 7B Q4 需求约 6.4 GiB：物理占比 40% → 可以运行；但已超过当前可用 3 GiB。
        let fit = assess_fit((4.8 * GIB as f64) as u64, &p);
        assert_eq!(fit.level, "comfortable");
        assert!(fit.detail.contains("当前可用仅"), "detail = {}", fit.detail);
    }

    #[test]
    fn assess_fit_reports_requirement_and_weight() {
        let p = with_usable(profile(16.0, 9.0), 9.0);
        let weight = (4.8 * GIB as f64) as u64;
        let fit = assess_fit(weight, &p);
        assert_eq!(fit.weight_bytes, weight);
        assert_eq!(fit.required_bytes, required_bytes(weight, estimate_kv_bytes()));
        assert!(fit.detail.contains("8K 上下文"));
    }
}
