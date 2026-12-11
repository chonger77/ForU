//! 模型格式识别与本机兼容判定。
//!
//! 纯函数，不访问网络与文件系统；用于粘贴链接后的即时提示，不替代加载时的内存预检。

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 从仓库 config.json 提取的架构元数据，供下载前的引擎兼容预检使用。
#[derive(Debug, Clone, Default)]
pub struct ModelArchInfo {
    pub model_type: Option<String>,
    pub architectures: Vec<String>,
    /// auto_map.AutoModel / AutoModelForCausalLM：非空表示依赖 transformers 自定义代码。
    pub auto_model: Option<String>,
    /// MLX 量化配置：有此字段时 safetensors 目录实际由 MLX 加载。
    pub mlx_quantized: bool,
}

impl ModelArchInfo {
    pub fn from_json(value: &Value) -> Self {
        let model_type = value
            .get("model_type")
            .and_then(Value::as_str)
            .map(str::to_string);
        let architectures = value
            .get("architectures")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let auto_map = value.get("auto_map");
        let auto_model = auto_map
            .and_then(|map| map.get("AutoModelForCausalLM"))
            .or_else(|| auto_map.and_then(|map| map.get("AutoModel")))
            .and_then(Value::as_str)
            .map(str::to_string);
        let mlx_quantized = value
            .get("quantization")
            .and_then(Value::as_object)
            .is_some_and(|quantization| {
                quantization
                    .get("bits")
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
                    > 0
                    && quantization
                        .get("group_size")
                        .and_then(Value::as_u64)
                        .unwrap_or(0)
                        > 0
            });
        Self {
            model_type,
            architectures,
            auto_model,
            mlx_quantized,
        }
    }
}

/// 已确认与本机引擎存在架构级冲突的模型类型。
/// 三元组：(model_type, 原因, 仍然可以加载的格式)。
/// 空数组表示所有格式都不可加载；列出格式时表示只有这些格式可用。
const UNSUPPORTED_MODEL_TYPES: &[(&str, &str, &[&str])] = &[
    (
        "mistral_contrastive",
        "这是对比式多模态嵌入（检索）模型，只输出向量、不做文本生成；llama.cpp 与 mistral.rs 均未实现该架构",
        &[],
    ),
    (
        "nanbeige",
        "Nanbeige 小模型采用循环 Transformer（同一组层权重在推理时重复运行多次），mistral.rs 0.9.5 未实现该架构，会把 Safetensors 报成 Unsupported CausalLM model class；llama.cpp 已支持其 GGUF（含 num_loops 元数据）",
        &["gguf"],
    ),
];

/// 只判断「已知架构不兼容」，不检查 config 结构是否完整。
///
/// 下载前预检与本地加载共用这一层；本地模型可能来自旧版本下载，
/// 不能因为 config 缺字段就突然拒绝用户已经下载过的模型。
pub fn known_arch_issue(format: &str, info: Option<&ModelArchInfo>) -> Option<String> {
    let info = info?;
    let model_type = info.model_type.as_deref()?;
    let (_, why, supported_formats) = UNSUPPORTED_MODEL_TYPES
        .iter()
        .find(|(name, _, _)| name.eq_ignore_ascii_case(model_type))?;
    if supported_formats.contains(&format) {
        return None;
    }
    Some(format!(
        "架构「{model_type}」不可加载：{why}（{format} 走 {}）。请改用支持对话/生成的主流模型（Qwen、Llama、Gemma 等）的 GGUF 或 Safetensors 版本。",
        engine_name(format)
    ))
}

fn engine_name(format: &str) -> &'static str {
    match format {
        "gguf" => "llama.cpp",
        "safetensors" => "mistral.rs",
        _ => "本地引擎",
    }
}

/// 下载前的架构级预检：返回 `Some(原因)` 表示明确不可加载。
///
/// `None` 表示元数据不足或没有发现已知问题——不阻断下载，
/// 真正的兼容性仍由加载时的引擎决定。这样可以避免误伤架构清单之外的模型。
pub fn arch_issue(format: &str, info: Option<&ModelArchInfo>) -> Option<String> {
    let info = info?;
    if let Some(reason) = known_arch_issue(format, Some(info)) {
        return Some(reason);
    }

    // mistral.rs 要求 config.json 里恰好一个 architecture；
    // 缺失或多于一个都会在启动阶段报 "Expected exactly one architecture in config"。
    // 有 MLX 量化配置的 safetensors 实际由 MLX 加载，不适用此规则。
    if format == "safetensors" && !info.mlx_quantized {
        if info.architectures.len() > 1 {
            return Some(format!(
                "config.json 声明了多个架构（{}），mistral.rs 要求恰好一个架构，无法加载。",
                info.architectures.join("、")
            ));
        }
        if info.architectures.is_empty() {
            let auto_map_hint = if info.auto_model.is_some() {
                "，且通过 auto_map 指向自定义模型代码（需 transformers 动态执行）"
            } else {
                ""
            };
            return Some(format!(
                "config.json 缺少 architectures 字段{auto_map_hint}，mistral.rs 无法确定模型架构（会报 Expected exactly one architecture in config），无法加载。请改用提供标准 architectures 声明的模型。"
            ));
        }
    }
    None
}

/// gguf / safetensors / onnx 全平台可用；mlx 仅 Apple Silicon（macOS arm64）。
pub fn format_of_file(path: &str) -> &'static str {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".gguf") {
        "gguf"
    } else if lower.ends_with(".npz") {
        "mlx"
    } else if lower.ends_with(".safetensors") {
        "safetensors"
    } else {
        "unknown"
    }
}

/// 是否占用运行时内存的权重文件。
///
/// 解析阶段据此把 bundle 内多个分片的体积相加；config / tokenizer / chat_template
/// 等配置只有几 KB，计入会虚增估算且没有意义。
pub fn is_weight_file(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".safetensors")
        || lower.ends_with(".npz")
        || lower.ends_with(".gguf")
        || lower.ends_with(".onnx")
        || lower.ends_with(".onnx.data")
        || lower.ends_with(".bin")
}

/// 仓库里单个文件的角色：决定它能不能当模型跑、要不要和主模型放在一起。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FileRole {
    /// 主权重：可以直接加载运行。
    Main,
    /// 视觉投影（mmproj）：配套主模型才能传图。
    Projector,
    /// MTP / 草稿权重：推测解码加速用，需与主模型配套。
    Draft,
    /// LoRA / 适配器：挂在主模型上的微调增量。
    Adapter,
    /// 量化校准矩阵（imatrix）：量化参考数据，运行不需要。
    Imatrix,
    /// 运行时配置（config / 分片索引 / 多模态处理器配置）。
    Config,
    /// 分词器与词表。
    Tokenizer,
    /// 对话模板。
    ChatTemplate,
    /// 说明文档 / 许可证 / 仓库元数据。
    Doc,
    /// 其它未识别文件。
    Other,
}

/// 文件角色的可展示说明：标签 + 它到底是做什么用的。
#[derive(Debug, Clone)]
pub struct FileRoleInfo {
    pub role: FileRole,
    pub label: &'static str,
    pub detail: String,
    /// 能否作为模型直接加载运行（只有主权重为 true）。
    pub runnable: bool,
}

impl FileRoleInfo {
    fn new(role: FileRole, label: &'static str, detail: impl Into<String>) -> Self {
        Self {
            role,
            label,
            detail: detail.into(),
            runnable: matches!(role, FileRole::Main),
        }
    }
}

/// 把路径切成小写 token：`-` `_` `.` `/` 与空格都算分隔符。
/// 用整词而不是 `contains`，避免 `mtp` 命中 `prompt`、`lora` 命中 `floral` 这类误判。
fn path_tokens(lower: &str) -> Vec<&str> {
    lower
        .split(['-', '_', '.', '/', ' '])
        .filter(|token| !token.is_empty())
        .collect()
}

/// 量化档位的可展示说明：解释「BF16 和 F16 有什么区别」「Q8_0 值不值得选」。
///
/// 主模型 / 视觉投影 / MTP 草稿都会在下载列表里显示这段文字，避免只看到
/// 文件名与体积、不知道差异。
pub fn quant_guidance(path: &str) -> Option<&'static str> {
    match crate::infra::scanner::infer_quant(path).as_deref() {
        Some("Q4_K_M") => Some("4 位中等量化：体积约为 16 位权重的 1/4，质量损失很小，通用首选"),
        Some("Q4_K_S") => Some("4 位小体积量化：比 Q4_K_M 更省内存，质量略低"),
        Some("Q4_0") => Some("4 位基础量化：体积最小的一档，质量损失比 Q4_K_M 更明显"),
        Some("Q5_K_M") => Some("5 位中等量化：质量比 Q4_K_M 更接近原模型，体积适中"),
        Some("Q5_K_S") => Some("5 位小体积量化：质量优于 4 位，体积仍较小"),
        Some("Q6_K") => Some("6 位量化：质量接近无损，体积大于 Q4 / Q5"),
        Some("Q8_0") => Some("8 位量化：接近无损，体积约为 16 位的一半；小模型或追求质量时首选"),
        Some("F16") => Some("16 位半精度：无量化损失，体积最大；与 BF16 大小几乎相同，兼容性更广"),
        Some("BF16") => Some("BF16：动态范围比 F16 大、体积几乎相同；个别旧设备或工具链支持不如 F16"),
        Some("Q3_K_M") => Some("3 位量化：更省内存，质量损失明显，适合内存紧张的机器"),
        _ => None,
    }
}

/// 判定一个仓库文件的角色并给出可展示的用途说明。
pub fn classify_file(path: &str) -> FileRoleInfo {
    let lower = path.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    let tokens = path_tokens(&lower);
    let has = |needle: &str| tokens.iter().any(|token| *token == needle);

    if is_weight_file(path) {
        // 与 scanner::is_mmproj_name 保持同一套判定：投影权重不能单独聊天。
        if name.ends_with(".gguf") && (name.contains("mmproj") || name.contains("projector")) {
            return FileRoleInfo::new(
                FileRole::Projector,
                "视觉投影",
                "把图片编码成主模型能读懂的向量；不能单独聊天，必须和主模型放在同一目录才能传图",
            );
        }
        if has("mtp") || has("draft") || has("eagle") || has("medusa") || has("speculative") {
            return FileRoleInfo::new(
                FileRole::Draft,
                "MTP / 草稿权重",
                "推测解码用的草稿模型：主模型生成时由它先猜几个 token 再一起验证，可明显提速；下载时与主模型放在同一目录，加载主模型会自动尝试启用，运行时不支持时自动回退普通模式",
            );
        }
        if has("lora") || has("adapter") {
            return FileRoleInfo::new(
                FileRole::Adapter,
                "LoRA / 适配器",
                "挂载在主模型上的微调增量权重，不能单独运行",
            );
        }
        // imatrix 只在非模型后缀上判定：gguf / safetensors 一定是模型权重，
        // 名字里带 imatrix 的权重更可能只是量化版本，不能因此把它从模型列表里摘掉。
        if has("imatrix") && !name.ends_with(".gguf") && !name.ends_with(".safetensors") {
            return FileRoleInfo::new(
                FileRole::Imatrix,
                "量化校准矩阵",
                "量化时用来保留精度的校准数据，运行模型不需要",
            );
        }
        // 量化说明直接写进 detail：下载选择列表会把它显示在文件下方，
        // 解决 BF16 / F16 大小一样、Q8_0 之类难以抉择的问题。
        let detail = quant_guidance(path).unwrap_or("模型本体，下载后即可加载运行");
        return FileRoleInfo::new(FileRole::Main, "主模型权重", detail);
    }

    if name.starts_with("tokenizer")
        || matches!(
            name,
            "vocab.json" | "vocab.txt" | "merges.txt" | "spiece.model" | "sentencepiece.bpe.model"
        )
    {
        return FileRoleInfo::new(
            FileRole::Tokenizer,
            "分词器",
            "把文字切成 token 的词表与规则，缺了模型无法生成",
        );
    }
    if name.contains("chat_template") || name.ends_with(".jinja") {
        return FileRoleInfo::new(
            FileRole::ChatTemplate,
            "对话模板",
            "决定多轮对话与系统提示如何拼成模型输入",
        );
    }
    if name.ends_with(".json") || name.ends_with(".yaml") || name.ends_with(".yml") {
        let detail = if name == "config.json" || name == "configuration.json" {
            "模型结构与超参配置，引擎加载时必需"
        } else if name == "generation_config.json" {
            "默认生成参数（温度 / top_p / 最大长度等）"
        } else if name.ends_with(".index.json") {
            "分片索引：记录每个张量在哪个分片文件里，多分片模型缺它无法拼装"
        } else if name == "genai_config.json" {
            "ONNX Runtime GenAI 运行时配置"
        } else if name.contains("preprocessor") || name.contains("processor") {
            "多模态处理器配置（图片 / 视频预处理），多模态模型加载必需"
        } else {
            "运行时配置：模型加载时会读取的小文件"
        };
        return FileRoleInfo::new(FileRole::Config, "运行时配置", detail);
    }
    if name.ends_with(".md")
        || matches!(
            name,
            "readme" | "license" | "notice" | ".gitattributes" | ".gitignore"
        )
    {
        return FileRoleInfo::new(
            FileRole::Doc,
            "文档",
            "说明文档 / 许可证 / 仓库元数据，运行模型不需要",
        );
    }
    if has("imatrix") || name.ends_with(".imatrix") {
        return FileRoleInfo::new(
            FileRole::Imatrix,
            "量化校准矩阵",
            "量化时用来保留精度的校准数据，运行模型不需要",
        );
    }
    FileRoleInfo::new(FileRole::Other, "其它文件", "未识别用途的文件")
}

/// 是否是「长得像权重、但不能单独当模型运行」的附属文件（MTP / LoRA / imatrix）。
/// 解析结果要把它们从可选模型列表里摘掉，避免和主模型混在一起被当成模型下载。
pub fn is_special_weight(path: &str) -> bool {
    matches!(
        classify_file(path).role,
        FileRole::Draft | FileRole::Adapter | FileRole::Imatrix
    )
}

/// HF 权重目录运行必需文件。
///
/// 策略：宁可多下一个几 KB 的配置，也绝不能漏掉导致模型无法识别/加载的文件。
/// 历史教训：`mlx-community/Qwen3.5-9B-MLX-4bit` 曾因漏掉以下文件，下载后
/// Rapid 识别不出（自己软件也因缺索引无法正确加载分片）：
/// - `model.safetensors.index.json`：多分片权重的映射索引，缺了就不知道分片怎么拼。
/// - `preprocessor_config.json` / `processor_config.json` / `video_preprocessor_config.json`：
///   多模态模型（Qwen3.5-VL 等）的处理器配置，缺了加载直接失败。
/// - `chat_template.jinja` / `vocab.json`：对话模板与词表。
fn is_bundle_required(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);

    // 明确排除的非运行时文件（文档/许可证，部分体积不小）。
    if matches!(
        name,
        "readme.md"
            | "readme"
            | ".gitattributes"
            | ".gitignore"
            | "license"
            | "license.md"
            | "license.txt"
            | "notice"
    ) {
        return false;
    }

    // 权重文件。ONNX 外部数据 `.onnx.data` 必须一起下，否则加载缺权重。
    if lower.ends_with(".safetensors") || lower.ends_with(".npz") || lower.ends_with(".gguf") {
        return true;
    }
    if name.starts_with("model") && (name.ends_with(".onnx") || name.ends_with(".onnx.data")) {
        return true;
    }

    // 所有 json / jinja 配置：HF 生态的运行时配置几乎都是这类，
    // 且单个文件通常只有几 KB。全量收下可覆盖分片索引、多模态处理器配置、
    // chat_template、tokenizer_config、generation_config 等，无需逐项列举。
    if name.ends_with(".json") || name.ends_with(".jinja") {
        return true;
    }

    // 分词器词表中非 json 后缀的部分。
    if matches!(name, "merges.txt" | "tokenizer.model" | "vocab.txt") {
        return true;
    }

    false
}

/// 从仓库文件列表推断整体格式与需要下载的文件。
/// - 含 config.json + safetensors → MLX bundle（返回完整必需文件集，扁平下载后仍可被 scanner 识别）
/// - 含 .gguf → GGUF（返回所有 gguf 路径）
/// - 否则 unknown
pub fn detect_repo_format(files: &[String]) -> (&'static str, Vec<String>) {
    let gguf: Vec<String> = files
        .iter()
        .filter(|f| f.to_ascii_lowercase().ends_with(".gguf"))
        .cloned()
        .collect();
    if !gguf.is_empty() {
        return ("gguf", gguf);
    }

    let has_genai_config = files
        .iter()
        .any(|f| f.to_ascii_lowercase().rsplit('/').next() == Some("genai_config.json"));
    let has_onnx = files.iter().any(|f| {
        let lower = f.to_ascii_lowercase();
        let name = lower.rsplit('/').next().unwrap_or(&lower);
        name.starts_with("model") && name.ends_with(".onnx")
    });
    if has_genai_config && has_onnx {
        let bundle: Vec<String> = files.iter().filter(|f| is_bundle_required(f)).cloned().collect();
        return ("onnx", bundle);
    }

    let has_config = files
        .iter()
        .any(|f| f.to_ascii_lowercase().rsplit('/').next() == Some("config.json"));
    let has_weights = files.iter().any(|f| {
        let lower = f.to_ascii_lowercase();
        lower.ends_with(".safetensors") || lower.ends_with(".npz")
    });
    if has_config && has_weights {
        // 保留仓库内原始相对路径：下载器用它构造 resolve URL，落地时才拍平成文件名。
        let bundle: Vec<String> = files.iter().filter(|f| is_bundle_required(f)).cloned().collect();
        let has_npz = files.iter().any(|f| f.to_ascii_lowercase().ends_with(".npz"));
        return (if has_npz { "mlx" } else { "safetensors" }, bundle);
    }
    ("unknown", Vec::new())
}

/// 判定格式能否在本机加载。`is_apple_silicon` 由调用方从 HardwareProfile 传入。
pub fn support(format: &str, is_apple_silicon: bool) -> (bool, String) {
    match format {
        "gguf" => (
            true,
            "GGUF 可由 llama.cpp 加载，全平台可用。".into(),
        ),
        "mlx" if is_apple_silicon => (
            true,
            "MLX 适用于 Apple Silicon，将下载完整模型目录。".into(),
        ),
        "mlx" => (
            false,
            "MLX 仅支持 Apple Silicon（M 系列芯片）；当前设备请使用 GGUF / Safetensors 格式。".into(),
        ),
        "safetensors" => (
            true,
            "Safetensors 权重由 mistral.rs 直接加载，将下载完整模型目录。".into(),
        ),
        "onnx" => (
            true,
            "ONNX Runtime GenAI 模型将下载完整目录并本地运行。".into(),
        ),
        _ => (
            false,
            "未识别的模型格式，当前支持 GGUF、Safetensors、ONNX 与 MLX。".into(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifies_formats() {
        assert_eq!(format_of_file("a/b/model.Q4_K_M.gguf"), "gguf");
        assert_eq!(format_of_file("weights-00001-of-00002.safetensors"), "safetensors");
        assert_eq!(format_of_file("README.md"), "unknown");
    }

    #[test]
    fn detects_safetensors_bundle() {
        let files = vec![
            "config.json".into(),
            "tokenizer.json".into(),
            "tokenizer_config.json".into(),
            "README.md".into(),
            "sub/weights-00001-of-00002.safetensors".into(),
        ];
        let (format, weights) = detect_repo_format(&files);
        assert_eq!(format, "safetensors");
        // 必需文件全部包含且保留原始路径（供 resolve URL 使用），README 被排除。
        assert!(weights.contains(&"config.json".into()));
        assert!(weights.contains(&"tokenizer.json".into()));
        assert!(weights.contains(&"sub/weights-00001-of-00002.safetensors".into()));
        assert!(!weights.contains(&"README.md".into()));
    }

    #[test]
    fn detects_sharded_multimodal_bundle_keeps_index_and_processor_configs() {
        // 复现 mlx-community/Qwen3.5-9B-MLX-4bit 的真实文件列表：
        // 曾因白名单漏掉 index / 多模态配置，导致下载后 Rapid 无法识别。
        let files = vec![
            ".gitattributes".into(),
            "README.md".into(),
            "config.json".into(),
            "chat_template.jinja".into(),
            "model-00001-of-00002.safetensors".into(),
            "model-00002-of-00002.safetensors".into(),
            "model.safetensors.index.json".into(),
            "preprocessor_config.json".into(),
            "processor_config.json".into(),
            "tokenizer.json".into(),
            "tokenizer_config.json".into(),
            "video_preprocessor_config.json".into(),
            "vocab.json".into(),
        ];
        let (format, bundle) = detect_repo_format(&files);
        assert_eq!(format, "safetensors");
        // 分片索引 —— Rapid / mlx-lm 拼装分片权重的必需文件。
        assert!(bundle.contains(&"model.safetensors.index.json".into()));
        // 多模态处理器配置 —— Qwen3.5-VL 加载必需。
        assert!(bundle.contains(&"preprocessor_config.json".into()));
        assert!(bundle.contains(&"processor_config.json".into()));
        assert!(bundle.contains(&"video_preprocessor_config.json".into()));
        // 对话模板与词表。
        assert!(bundle.contains(&"chat_template.jinja".into()));
        assert!(bundle.contains(&"vocab.json".into()));
        // 两个分片都在。
        assert_eq!(bundle.iter().filter(|f| f.ends_with(".safetensors")).count(), 2);
        // 无关文件仍被排除。
        assert!(!bundle.contains(&"README.md".into()));
        assert!(!bundle.contains(&".gitattributes".into()));
    }

    #[test]
    fn detects_onnx_bundle() {
        let files = vec![
            "genai_config.json".into(),
            "tokenizer.json".into(),
            "model.onnx".into(),
            "model.onnx.data".into(),
            "README.md".into(),
        ];
        let (format, weights) = detect_repo_format(&files);
        assert_eq!(format, "onnx");
        assert!(weights.contains(&"model.onnx".into()));
        assert!(weights.contains(&"genai_config.json".into()));
        assert!(!weights.contains(&"README.md".into()));
    }

    #[test]
    fn detects_gguf_variants() {
        let files = vec![
            "README.md".into(),
            "model-q4_k_m.gguf".into(),
            "model-q8_0.gguf".into(),
        ];
        let (format, weights) = detect_repo_format(&files);
        assert_eq!(format, "gguf");
        assert_eq!(weights.len(), 2);
    }

    #[test]
    fn mlx_requires_apple_silicon() {
        assert!(support("mlx", true).0);
        assert!(!support("mlx", false).0);
        assert!(support("gguf", false).0);
        assert!(support("safetensors", false).0);
        assert!(support("onnx", true).0);
    }

    #[test]
    fn rejects_contrastive_embedding_model_before_download() {
        // mistralai/Mistral-Multimodal-Embed-1B 的真实 config.json 特征：
        // model_type = mistral_contrastive，无 architectures，auto_map 指向自定义代码。
        let config: Value = serde_json::from_str(
            r#"{
                "model_type": "mistral_contrastive",
                "auto_map": {
                    "AutoConfig": "configuration_mistral_contrastive.MistralContrastiveConfig",
                    "AutoModel": "modeling_mistral_contrastive.MistralContrastiveModel"
                }
            }"#,
        )
        .unwrap();
        let info = ModelArchInfo::from_json(&config);
        for format in ["gguf", "safetensors"] {
            let reason = arch_issue(format, Some(&info)).expect("应提前判定不可加载");
            assert!(reason.contains("mistral_contrastive"));
            assert!(reason.contains("不可加载"));
        }
    }

    #[test]
    fn rejects_nanbeige_safetensors_but_keeps_its_gguf() {
        let config: Value = serde_json::from_str(
            r#"{
                "model_type": "nanbeige",
                "architectures": ["NanbeigeForCausalLM"],
                "num_loops": 2
            }"#,
        )
        .unwrap();
        let info = ModelArchInfo::from_json(&config);
        let reason = arch_issue("safetensors", Some(&info))
            .expect("循环 Transformer 的 Safetensors 应被预检拦下");
        assert!(reason.contains("nanbeige"));
        assert!(reason.contains("llama.cpp"));
        // llama.cpp 已支持带 num_loops 元数据的 GGUF，不能误伤。
        assert!(arch_issue("gguf", Some(&info)).is_none());
    }

    #[test]
    fn rejects_safetensors_without_architectures_but_keeps_supported_models() {
        let missing: Value = serde_json::from_str(
            r#"{"model_type": "custom", "auto_map": {"AutoModel": "custom.Model"}}"#,
        )
        .unwrap();
        let info = ModelArchInfo::from_json(&missing);
        assert!(arch_issue("safetensors", Some(&info))
            .unwrap()
            .contains("Expected exactly one architecture"));

        let normal: Value = serde_json::from_str(
            r#"{"model_type": "llama", "architectures": ["LlamaForCausalLM"]}"#,
        )
        .unwrap();
        assert!(arch_issue("safetensors", Some(&ModelArchInfo::from_json(&normal))).is_none());
        assert!(arch_issue("gguf", Some(&ModelArchInfo::from_json(&normal))).is_none());
        // 元数据取不到时不阻断下载。
        assert!(arch_issue("gguf", None).is_none());
    }

    #[test]
    fn skips_architecture_rule_for_mlx_quantized_safetensors() {
        let config: Value = serde_json::from_str(
            r#"{
                "model_type": "llama",
                "quantization": {"bits": 4, "group_size": 64}
            }"#,
        )
        .unwrap();
        assert!(arch_issue("safetensors", Some(&ModelArchInfo::from_json(&config))).is_none());
    }

    #[test]
    fn weight_files_exclude_tiny_configs() {
        assert!(is_weight_file("model-00001-of-00002.safetensors"));
        assert!(is_weight_file("weights.npz"));
        assert!(is_weight_file("model.q4_k_m.gguf"));
        assert!(is_weight_file("model.onnx.data"));
        assert!(!is_weight_file("config.json"));
        assert!(!is_weight_file("model.safetensors.index.json"));
        assert!(!is_weight_file("tokenizer.json"));
        assert!(!is_weight_file("chat_template.jinja"));
        assert!(!is_weight_file("README.md"));
    }

    #[test]
    fn classifies_mtp_apart_from_main_models() {
        // JetBrains/Mellum2.1-12B-A2.5B-Instruct-GGUF 的真实文件列表：
        // mtp 权重和主模型混在同一个仓库里，解析时必须能分开。
        let main = classify_file("Mellum2.1-12B-A2.5B-Instruct-Q6_K.gguf");
        assert_eq!(main.role, FileRole::Main);
        assert!(main.runnable);
        assert!(!is_special_weight("Mellum2.1-12B-A2.5B-Instruct-Q6_K.gguf"));

        for mtp in [
            "mtp-Mellum2.1-12B-A2.5B-Instruct-BF16.gguf",
            "mtp/Mellum2.1-12B-A2.5B-Instruct-MTP-Q4_K_M.gguf",
        ] {
            let info = classify_file(mtp);
            assert_eq!(info.role, FileRole::Draft, "{mtp} 应识别为 MTP 草稿权重");
            assert!(!info.runnable);
            assert!(info.detail.contains("提速"));
            assert!(is_special_weight(mtp));
        }
    }

    #[test]
    fn classifies_other_repo_files_by_purpose() {
        assert_eq!(classify_file("mmproj-model-f16.gguf").role, FileRole::Projector);
        assert_eq!(classify_file("adapter_model.safetensors").role, FileRole::Adapter);
        assert_eq!(classify_file("ggml-imatrix-model.bin").role, FileRole::Imatrix);
        assert_eq!(classify_file("imatrix.dat").role, FileRole::Imatrix);
        assert_eq!(classify_file("config.json").role, FileRole::Config);
        assert_eq!(classify_file("model.safetensors.index.json").role, FileRole::Config);
        assert_eq!(classify_file("preprocessor_config.json").role, FileRole::Config);
        assert_eq!(classify_file("tokenizer.json").role, FileRole::Tokenizer);
        assert_eq!(classify_file("merges.txt").role, FileRole::Tokenizer);
        assert_eq!(classify_file("chat_template.jinja").role, FileRole::ChatTemplate);
        assert_eq!(classify_file("README.md").role, FileRole::Doc);
        assert_eq!(classify_file("notes.pdf").role, FileRole::Other);
    }

    #[test]
    fn token_matching_avoids_false_positives() {
        // 整词匹配：prompt / floral 这类名字不能被当成 MTP / LoRA。
        assert_eq!(classify_file("prompt-tuned-7b.gguf").role, FileRole::Main);
        assert_eq!(classify_file("floral-3b-instruct.gguf").role, FileRole::Main);
        // 真正的权重即使名字里带 imatrix 也仍然是模型。
        assert_eq!(classify_file("model-imatrix-q4.gguf").role, FileRole::Main);
    }
}
