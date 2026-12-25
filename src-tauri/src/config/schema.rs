// ParamSchema：模型参数与系统配置的**权威定义**。
//
// 单一数据源原则：
// - 参数的 id / 标签 / 类型 / 默认值 / 范围 / 选项 / 适用模型类型
//   **只在这里定义一次**。
// - Rust 运行时从本文件读取默认值与校验规则；
// - TypeScript 侧由 `build.rs` 在编译期自动生成 `src/lib/generated/config-schema.ts`，
//   前端不再手写任何参数默认值或下拉选项。
//
// 本文件被 `build.rs` 以 `include!` 方式载入，因此**不能**使用 `//!` 内联文档注释，
// 也不能引用 crate 内其它模块，只能使用 `serde` / `serde_json`。

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 参数值的类型。决定前端渲染哪种控件。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ValueType {
    /// 单行文本。
    String,
    /// 浮点数。
    Number,
    /// 整数。
    Integer,
    /// 开关。
    Boolean,
    /// 下拉单选（选项来自 `options`）。
    Select,
    /// 多行文本。
    TextArea,
    /// 字符串数组（每行一项）。
    StringArray,
}

impl ValueType {
    /// 前端渲染用的控件标识。
    pub fn as_str(&self) -> &'static str {
        match self {
            ValueType::String => "string",
            ValueType::Number => "number",
            ValueType::Integer => "integer",
            ValueType::Boolean => "boolean",
            ValueType::Select => "select",
            ValueType::TextArea => "textArea",
            ValueType::StringArray => "stringArray",
        }
    }
}

/// 配置作用域。决定配置存放在哪一层、谁可以覆盖谁。
///
/// 优先级从低到高：`System < Module < User < Model < Workspace`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ConfigScope {
    /// 系统级：出厂默认、内置目录、运行时描述等。
    System,
    /// 模块级：某个功能模块自己的配置。
    Module,
    /// 用户级：用户全局偏好。
    User,
    /// 模型级：单个模型的参数覆盖。
    Model,
    /// 工作区级：某个工作区的参数覆盖。
    Workspace,
}

impl ConfigScope {
    /// 作用域标识前缀，落库时作为 `scope` 的一部分。
    pub fn as_str(&self) -> &'static str {
        match self {
            ConfigScope::System => "system",
            ConfigScope::Module => "module",
            ConfigScope::User => "user",
            ConfigScope::Model => "model",
            ConfigScope::Workspace => "workspace",
        }
    }

    /// 解析作用域字符串。
    pub fn parse(raw: &str) -> Option<ConfigScope> {
        match raw {
            "system" => Some(ConfigScope::System),
            "module" => Some(ConfigScope::Module),
            "user" => Some(ConfigScope::User),
            "model" => Some(ConfigScope::Model),
            "workspace" => Some(ConfigScope::Workspace),
            _ => None,
        }
    }
}

/// 下拉选项。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParamOption {
    /// 实际存储值。
    pub value: String,
    /// 界面展示文本。
    pub label: String,
    /// 补充说明（可选）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl ParamOption {
    /// 构造一个选项。
    pub fn new(value: &str, label: &str) -> ParamOption {
        ParamOption {
            value: value.to_string(),
            label: label.to_string(),
            description: None,
        }
    }

    /// 构造一个带说明的选项。
    pub fn with_desc(value: &str, label: &str, description: &str) -> ParamOption {
        ParamOption {
            value: value.to_string(),
            label: label.to_string(),
            description: Some(description.to_string()),
        }
    }
}

/// 一个参数的完整描述。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParamSchema {
    /// 参数唯一标识（权威 key）。落库时用它关联配置值。
    pub id: String,
    /// 界面标签。
    pub label: String,
    /// 说明文案。
    #[serde(default)]
    pub description: String,
    /// 值类型。
    pub value_type: ValueType,
    /// 默认值（权威来源）。
    pub default: Value,
    /// 是否必填。
    #[serde(default)]
    pub required: bool,
    /// 是否属于高级参数（界面上折叠）。
    #[serde(default)]
    pub advanced: bool,
    /// 数值下限（Number / Integer 有效）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    /// 数值上限（Number / Integer 有效）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    /// 数值步进（Number / Integer 有效）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<f64>,
    /// 下拉选项（Select 有效）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<ParamOption>,
    /// 适用的模型格式。`["*"]` 表示全部适用。
    ///
    /// 例：`["gguf"]` 仅 llama.cpp 生效；`["mlx", "safetensors", "onnx"]`
    /// 表示这三类运行时生效。界面据此隐藏不适用的参数。
    #[serde(default = "default_applies_to")]
    pub applies_to: Vec<String>,
    /// 改后是否免重启即时生效。
    #[serde(default)]
    pub hot_reload: bool,
    /// 改后是否需要重启应用或重新加载模型。
    #[serde(default)]
    pub requires_restart: bool,
    /// 所属作用域。
    pub scope: ConfigScope,
    /// 分组名（界面按组分区展示）。
    #[serde(default)]
    pub group: String,
    /// 是否敏感（凭据类）：值不进普通配置表，存系统钥匙串。
    #[serde(default)]
    pub sensitive: bool,
}

fn default_applies_to() -> Vec<String> {
    vec!["*".to_string()]
}

impl ParamSchema {
    /// 构造一个参数描述（其余字段用默认值）。
    fn base(id: &str, label: &str, value_type: ValueType, default: Value) -> ParamSchema {
        ParamSchema {
            id: id.to_string(),
            label: label.to_string(),
            description: String::new(),
            value_type,
            default,
            required: false,
            advanced: false,
            min: None,
            max: None,
            step: None,
            options: Vec::new(),
            applies_to: default_applies_to(),
            hot_reload: true,
            requires_restart: false,
            scope: ConfigScope::User,
            group: String::new(),
            sensitive: false,
        }
    }

    /// 补上说明文案。
    pub fn desc(mut self, description: &str) -> ParamSchema {
        self.description = description.to_string();
        self
    }

    /// 标记为高级参数。
    pub fn advanced(mut self) -> ParamSchema {
        self.advanced = true;
        self
    }

    /// 设置数值范围与步进。
    pub fn range(mut self, min: f64, max: f64, step: f64) -> ParamSchema {
        self.min = Some(min);
        self.max = Some(max);
        self.step = Some(step);
        self
    }

    /// 设置下拉选项。
    pub fn options(mut self, options: Vec<ParamOption>) -> ParamSchema {
        self.options = options;
        self
    }

    /// 设置适用的模型格式。
    pub fn applies(mut self, formats: &[&str]) -> ParamSchema {
        self.applies_to = formats.iter().map(|s| s.to_string()).collect();
        self
    }

    /// 标记为改后需要重启 / 重新加载模型。
    pub fn needs_restart(mut self) -> ParamSchema {
        self.hot_reload = false;
        self.requires_restart = true;
        self
    }

    /// 设置作用域。
    pub fn scope(mut self, scope: ConfigScope) -> ParamSchema {
        self.scope = scope;
        self
    }

    /// 设置分组。
    pub fn group(mut self, group: &str) -> ParamSchema {
        self.group = group.to_string();
        self
    }

    /// 标记为敏感（存系统钥匙串，不落普通配置表）。
    pub fn sensitive(mut self) -> ParamSchema {
        self.sensitive = true;
        self
    }

    /// 标记为必填。
    pub fn required(mut self) -> ParamSchema {
        self.required = true;
        self
    }
}

/// 内置的全部参数 Schema。
///
/// ⚠️ 这里是**模型参数定义的唯一权威来源**。新增参数只改这里，
/// 前端表单与后端默认值会自动跟随（TS 类型由 `build.rs` 生成）。
pub fn builtin_schemas() -> Vec<ParamSchema> {
    vec![
        // ===== 采样参数 =====
        ParamSchema::base(
            "temperature",
            "温度",
            ValueType::Number,
            serde_json::json!(0.7),
        )
        .desc("采样随机性。越高越发散，0 附近更确定")
        .range(0.0, 2.0, 0.05),
        ParamSchema::base("topP", "Top P", ValueType::Number, serde_json::json!(0.95))
            .desc("核采样阈值。越小越保守")
            .range(0.05, 1.0, 0.01),
        ParamSchema::base(
            "maxTokens",
            "最大输出 tokens",
            ValueType::Integer,
            serde_json::json!(4096),
        )
        .desc("单次回复的输出上限")
        .range(64.0, 32768.0, 64.0),
        ParamSchema::base(
            "numCtx",
            "上下文长度 num_ctx",
            ValueType::Integer,
            serde_json::json!(0),
        )
        .desc("上下文窗口长度。0 表示沿用模型默认")
        .range(0.0, 262144.0, 1024.0)
        .applies(&["gguf"]),
        ParamSchema::base("topK", "Top K", ValueType::Integer, serde_json::json!(0))
            .desc("每步从概率最高的 k 个候选中采样。0 表示不覆盖")
            .range(0.0, 100000.0, 1.0)
            .advanced(),
        ParamSchema::base("minP", "Min P", ValueType::Number, serde_json::json!(null))
            .desc("相对最高概率的采样阈值。null 表示沿用模型默认")
            .range(0.0, 1.0, 0.01)
            .advanced(),
        ParamSchema::base(
            "presencePenalty",
            "存在惩罚",
            ValueType::Number,
            serde_json::json!(null),
        )
        .desc("按「是否已出现过」惩罚重复主题")
        .range(-2.0, 2.0, 0.05)
        .advanced(),
        ParamSchema::base(
            "frequencyPenalty",
            "频率惩罚",
            ValueType::Number,
            serde_json::json!(null),
        )
        .desc("按出现频率惩罚重复内容")
        .range(-2.0, 2.0, 0.05)
        .advanced(),
        ParamSchema::base(
            "repeatPenalty",
            "重复惩罚",
            ValueType::Number,
            serde_json::json!(null),
        )
        .desc("抑制重复（Ollama 原生语义）")
        .range(0.0, 2.0, 0.05)
        .advanced(),
        ParamSchema::base("seed", "随机种子", ValueType::Integer, serde_json::json!(0))
            .desc("0 表示每次随机；固定值可复现输出")
        .range(0.0, 65535.0, 1.0)
        .advanced(),
        ParamSchema::base("stop", "停止序列", ValueType::StringArray, serde_json::json!([]))
            .desc("每行一个，命中即结束生成。留空沿用模型默认")
            .advanced(),
        ParamSchema::base(
            "extraBodyJson",
            "额外请求参数（JSON）",
            ValueType::TextArea,
            serde_json::json!(""),
        )
        .desc("逃生舱：透传本应用未内置的请求字段，非法 JSON 会被忽略")
        .advanced(),
        // ===== 行为模式 =====
        ParamSchema::base(
            "behaviorMode",
            "行为模式",
            ValueType::Select,
            serde_json::json!("native"),
        )
        .desc("原生模式不注入提示词、不覆盖采样参数，与终端 ollama run 一致")
        .options(vec![
            ParamOption::with_desc("native", "原生默认", "不注入、不覆盖，完全跟随模型与后端默认"),
            ParamOption::with_desc("custom", "自定义参数", "下方采样参数与提示词生效"),
        ])
        .group("behavior"),
        ParamSchema::base(
            "systemPrompt",
            "系统提示词",
            ValueType::TextArea,
            serde_json::json!(""),
        )
        .desc("对每个会话生效；仅自定义模式注入")
        .group("behavior"),
        // ===== 思考 =====
        ParamSchema::base(
            "thinkingEnabled",
            "允许模型思考",
            ValueType::Boolean,
            serde_json::json!(true),
        )
        .desc("总开关。关闭时无论思考等级如何都强制关闭思考")
        .group("thinking"),
        ParamSchema::base(
            "reasoningEffort",
            "思考等级",
            ValueType::Select,
            serde_json::json!("auto"),
        )
        .desc("全局默认；原生模式下也生效")
        .options(vec![
            ParamOption::with_desc("auto", "模型默认", "跟随模型模板自行决定"),
            ParamOption::with_desc("off", "关闭", "回复最快"),
            ParamOption::with_desc("low", "低", "快速思考"),
            ParamOption::with_desc("medium", "中", "均衡"),
            ParamOption::with_desc("high", "高", "深度思考"),
        ])
        .group("thinking"),
        // ===== 引擎 =====
        ParamSchema::base(
            "idleTimeoutMinutes",
            "模型空闲自动卸载",
            ValueType::Select,
            serde_json::json!(0),
        )
        .desc("引擎空闲多久后卸载权重以释放内存")
        .options(vec![
            ParamOption::with_desc("0", "从不", "模型常驻内存，首字最快"),
            ParamOption::with_desc("5", "空闲 5 分钟", ""),
            ParamOption::with_desc("15", "空闲 15 分钟", ""),
            ParamOption::with_desc("30", "空闲 30 分钟", ""),
            ParamOption::with_desc("60", "空闲 1 小时", ""),
            ParamOption::with_desc("120", "空闲 2 小时", ""),
        ])
        .group("engine"),
        ParamSchema::base(
            "llamaLoadMode",
            "权重加载模式",
            ValueType::Select,
            serde_json::json!("auto"),
        )
        .desc("auto/mmap 允许系统按需换页，权重大于物理内存时也能加载")
        .options(vec![
            ParamOption::with_desc("auto", "自动", ""),
            ParamOption::with_desc("mmap", "内存映射", "推荐"),
            ParamOption::with_desc("none", "直接读入", "更快但占用等量内存"),
            ParamOption::with_desc("mlock", "锁定内存", "禁止换页"),
            ParamOption::with_desc("mmap+mlock", "映射并锁定", ""),
            ParamOption::with_desc("dio", "直接 I/O", ""),
        ])
        .applies(&["gguf"])
        .group("engine"),
        ParamSchema::base(
            "llamaLazyMode",
            "张量懒加载",
            ValueType::Select,
            serde_json::json!("auto"),
        )
        .desc("仅在内存映射模式下生效")
        .options(vec![
            ParamOption::with_desc("auto", "自动", ""),
            ParamOption::with_desc("on", "开启", "按需加载张量，降低初始内存"),
            ParamOption::with_desc("off", "关闭", ""),
        ])
        .applies(&["gguf"])
        .group("engine"),
        ParamSchema::base(
            "llamaGpuLayers",
            "GPU 卸载层数",
            ValueType::Integer,
            serde_json::json!(99),
        )
        .desc("卸载到 GPU 的层数。99 = 全部卸载；清空恢复 99")
        .range(1.0, 999.0, 1.0)
        .applies(&["gguf"])
        .group("engine"),
        ParamSchema::base(
            "llamaTensorOverrides",
            "张量缓冲覆盖",
            ValueType::String,
            serde_json::json!(""),
        )
        .desc("如 per_layer_token_embd=CPU；留空表示不覆盖")
        .applies(&["gguf"])
        .advanced()
        .group("engine"),
        ParamSchema::base(
            "llamaNCpuMoe",
            "CPU MoE 专家层数",
            ValueType::Integer,
            serde_json::json!(0),
        )
        .desc("MoE 模型留在 CPU 的专家层数。0 = 交给引擎自动决定")
        .range(0.0, 999.0, 1.0)
        .applies(&["gguf"])
        .advanced()
        .group("engine"),
        ParamSchema::base(
            "llamaExtraArgs",
            "附加启动参数",
            ValueType::String,
            serde_json::json!(""),
        )
        .desc("如 --temp 1.0 --min-p 0.01；需重新加载模型生效")
        .applies(&["gguf"])
        .needs_restart()
        .advanced()
        .group("engine"),
        ParamSchema::base("turboMode", "极速模式", ValueType::Boolean, serde_json::json!(false))
            .desc("加大批处理并尝试免内存映射，内存占用更高")
            .applies(&["gguf"])
            .advanced()
            .group("engine"),
        // ===== 对话 =====
        ParamSchema::base(
            "contextMessages",
            "上下文消息数",
            ValueType::Integer,
            serde_json::json!(20),
        )
        .desc("发送给模型的最近会话消息数。越少首字越快")
        .range(4.0, 60.0, 2.0)
        .group("chat"),
        // ===== 检索 =====
        ParamSchema::base(
            "ragEnabled",
            "启用附件检索",
            ValueType::Boolean,
            serde_json::json!(true),
        )
        .desc("基于本地内容做 RAG 检索，让模型读懂你的资料")
        .group("retrieval"),
        ParamSchema::base(
            "embeddingModel",
            "嵌入模型",
            ValueType::String,
            serde_json::json!("nomic-embed-text"),
        )
        .desc("用于附件检索的向量模型")
        .group("retrieval"),
        // ===== 联网搜索 =====
        ParamSchema::base(
            "searchEnabled",
            "启用联网搜索",
            ValueType::Boolean,
            serde_json::json!(false),
        )
        .desc("向模型注入 web_search 工具，由模型自行决定是否调用")
        .group("search"),
        ParamSchema::base(
            "searchProvider",
            "搜索来源",
            ValueType::Select,
            serde_json::json!("bing"),
        )
        .desc("必应中国国内可直连，无需密钥")
        .options(vec![
            ParamOption::with_desc("bing", "必应中国", "推荐，国内可直连"),
            ParamOption::with_desc("duckduckgo", "DuckDuckGo", ""),
            ParamOption::with_desc("baidu", "百度", ""),
        ])
        .group("search"),
        ParamSchema::base(
            "searchResultCount",
            "注入结果条数",
            ValueType::Integer,
            serde_json::json!(5),
        )
        .desc("每次搜索提供给模型的条数")
        .range(1.0, 10.0, 1.0)
        .group("search"),
        // ===== Agent =====
        ParamSchema::base(
            "agentMaxRounds",
            "最多工具轮次",
            ValueType::Integer,
            serde_json::json!(10),
        )
        .desc("越大越能连续读文件、改代码并验证，但耗时更长")
        .range(2.0, 24.0, 1.0)
        .group("agent"),
        ParamSchema::base(
            "agentMaxReadKb",
            "单次读取上限",
            ValueType::Integer,
            serde_json::json!(256),
        )
        .desc("单位 KB；超出时模型会用 offset/limit 分段读取")
        .range(16.0, 8192.0, 16.0)
        .group("agent"),
        ParamSchema::base(
            "agentShellTimeoutSecs",
            "命令超时",
            ValueType::Integer,
            serde_json::json!(60),
        )
        .desc("单位秒；执行构建、测试时的硬上限")
        .range(5.0, 3600.0, 5.0)
        .group("agent"),
        ParamSchema::base(
            "agentMaxIndexFiles",
            "清单文件上限",
            ValueType::Integer,
            serde_json::json!(400),
        )
        .desc("工作区清单最多列出多少个文件")
        .range(50.0, 5000.0, 50.0)
        .group("agent"),
        ParamSchema::base(
            "agentApprovalTimeoutSecs",
            "审批超时",
            ValueType::Integer,
            serde_json::json!(300),
        )
        .desc("等待用户确认写文件/执行命令的超时；超时视为拒绝")
        .range(30.0, 3600.0, 30.0)
        .advanced()
        .group("agent"),
        ParamSchema::base(
            "agentExcludedDirs",
            "忽略目录",
            ValueType::String,
            serde_json::json!(""),
        )
        .desc("追加忽略的目录名，逗号分隔；与内置忽略表合并")
        .advanced()
        .group("agent"),
        ParamSchema::base(
            "agentTestCommand",
            "提交前检查命令",
            ValueType::String,
            serde_json::json!(""),
        )
        .desc("如 pnpm test；留空则让用户手动填写")
        .group("agent"),
        ParamSchema::base(
            "agentDiagnoseCommand",
            "自动诊断命令",
            ValueType::String,
            serde_json::json!(""),
        )
        .desc("留空 = 按项目类型自动检测（Cargo.toml / tsconfig.json / go.mod）")
        .advanced()
        .group("agent"),
        ParamSchema::base(
            "agentAutoDiagnose",
            "写后自动诊断",
            ValueType::Boolean,
            serde_json::json!(true),
        )
        .desc("写操作后自动运行项目诊断，把新增错误注入下一轮")
        .group("agent"),
        ParamSchema::base(
            "agentAutoCheckpoint",
            "写前自动检查点",
            ValueType::Boolean,
            serde_json::json!(true),
        )
        .desc("回合首次写操作前自动建立工作区检查点，可在时间线整体回退")
        .group("agent"),
        ParamSchema::base(
            "agentBuiltinTools",
            "内置文本工具协议",
            ValueType::Boolean,
            serde_json::json!(true),
        )
        .desc("为无原生工具调用的本地模型启用等效的文本协议")
        .advanced()
        .group("agent"),
        ParamSchema::base(
            "agentSubagentProvider",
            "子智能体外部服务",
            ValueType::String,
            serde_json::json!(""),
        )
        .desc("留空 = 子智能体跟随主对话模型")
        .advanced()
        .group("agent"),
        ParamSchema::base(
            "agentSubagentModel",
            "子智能体模型",
            ValueType::String,
            serde_json::json!(""),
        )
        .desc("走上面外部服务的协议")
        .advanced()
        .group("agent"),
        // ===== 下载 =====
        ParamSchema::base(
            "downloadConcurrency",
            "同时下载任务数",
            ValueType::Integer,
            serde_json::json!(3),
        )
        .desc("更多会互相抢带宽，更少会让批量下载排队过久")
        .range(1.0, 8.0, 1.0)
        .group("download"),
        ParamSchema::base(
            "downloadRateLimitKbps",
            "下载限速",
            ValueType::Integer,
            serde_json::json!(0),
        )
        .desc("单位 KB/s；0 表示不限速，所有任务共享这份预算")
        .range(0.0, 1048576.0, 256.0)
        .advanced()
        .group("download"),
        ParamSchema::base(
            "downloadAutoResume",
            "重启后自动续传",
            ValueType::Boolean,
            serde_json::json!(true),
        )
        .desc("重启应用后自动继续未完成的下载")
        .group("download"),
        // ===== 对外 API =====
        ParamSchema::base(
            "apiEnabled",
            "启用对外 API",
            ValueType::Boolean,
            serde_json::json!(false),
        )
        .desc("开启后监听本地端口，提供 OpenAI 兼容接口")
        .group("api"),
        ParamSchema::base("apiPort", "API 端口", ValueType::Integer, serde_json::json!(13300))
            .desc("仅监听 127.0.0.1。变更后自动重启监听")
            .range(1024.0, 65535.0, 1.0)
            .needs_restart()
            .group("api"),
        ParamSchema::base("apiKey", "API 密钥", ValueType::String, serde_json::json!(""))
            .desc("Bearer 令牌。留空时自动生成一次并保持稳定")
            .sensitive()
            .group("api"),
        // ===== 系统 =====
        ParamSchema::base(
            "launchAtLogin",
            "开机自动启动",
            ValueType::Boolean,
            serde_json::json!(false),
        )
        .desc("登录系统后自动启动应用")
        .group("system"),
        ParamSchema::base(
            "autoRecommend",
            "启动时推荐模型",
            ValueType::Boolean,
            serde_json::json!(true),
        )
        .desc("根据本机硬件推荐合适的模型")
        .group("system"),
        ParamSchema::base(
            "catalogSource",
            "在线模型目录来源",
            ValueType::Select,
            serde_json::json!("both"),
        )
        .desc("模型库搜索的默认来源")
        .options(vec![
            ParamOption::with_desc("both", "全部", "Hugging Face + ModelScope"),
            ParamOption::with_desc("hf", "Hugging Face", "自动镜像兜底"),
            ParamOption::with_desc("modelscope", "ModelScope", ""),
        ])
        .group("system"),
        ParamSchema::base("modelsDir", "模型目录", ValueType::String, serde_json::json!(""))
            .desc("自定义模型根目录。留空 = 使用默认的 ~/.foru/models")
            .group("system"),
        ParamSchema::base(
            "closeAction",
            "关闭窗口时",
            ValueType::Select,
            serde_json::json!("hide"),
        )
        .desc("点窗口关闭按钮的行为")
        .options(vec![
            ParamOption::with_desc("hide", "隐藏到 Dock", "后台运行，点 Dock 图标可恢复"),
            ParamOption::with_desc("quit", "完全退出程序", ""),
        ])
        .group("system"),
        // ===== CLI =====
        ParamSchema::base("cliApiKey", "CLI 密钥", ValueType::String, serde_json::json!(""))
            .desc("命令行工具访问本地 API 用的令牌")
            .sensitive()
            .group("cli"),
    ]
}

/// 按 id 查找内置 Schema。
pub fn find_builtin(id: &str) -> Option<ParamSchema> {
    builtin_schemas().into_iter().find(|s| s.id == id)
}

/// 内置 Schema 的 id 列表（校验用）。
pub fn builtin_ids() -> Vec<String> {
    builtin_schemas().into_iter().map(|s| s.id).collect()
}
