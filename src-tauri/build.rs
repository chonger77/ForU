//! 构建脚本：Tauri 构建 + 从 Rust 参数 Schema 生成 TypeScript 类型。
//!
//! 单一数据源保证：模型参数的 id / 类型 / 默认值 / 范围 / 下拉选项
//! **只在 `src/config/schema.rs` 定义一次**。本脚本在编译期把它生成成
//! `src/lib/generated/config-schema.ts`，前端直接引用该文件，
//! 不再手写任何参数默认值或下拉选项。
//!
//! 实现方式：`include!` 载入 `schema.rs`（它只依赖 serde / serde_json），
//! 调用 `builtin_schemas()` 拿到强类型定义，序列化成 JSON 后渲染 TS。
//! 这条路径是**类型安全**的 —— Rust 侧改了字段名或类型，编译期即报错，
//! 不会出现「解析文本漏掉某个字段」导致的静默漂移。
//!
//! 生成文件会提交进仓库（前端 `pnpm dev` 不经过 cargo 构建也能用），
//! 但**以 Rust 侧为准**：CI 会校验两者一致。

use std::path::{Path, PathBuf};

/// 生成产物相对路径。
const OUT_RELATIVE: &str = "../src/lib/generated/config-schema.ts";

/// 把 schema.rs 作为独立模块引入构建脚本。
mod schema {
    include!("src/config/schema.rs");
}

fn main() {
    tauri_build::build();

    // schema.rs 变化时重新生成。
    println!("cargo:rerun-if-changed=src/config/schema.rs");

    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_path = manifest.join(OUT_RELATIVE);

    let schemas = schema::builtin_schemas();
    let json = serde_json::to_string(&schemas).expect("序列化参数 Schema 失败");
    let ts = render_typescript(&schemas);

    if let Some(parent) = out_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    // 内容未变则不写盘，避免触发前端无意义的重新编译。
    let current = std::fs::read_to_string(&out_path).unwrap_or_default();
    if current != ts {
        if let Err(error) = std::fs::write(&out_path, &ts) {
            println!(
                "cargo:warning=写入 {} 失败：{error}",
                out_path.display()
            );
        }
    }

    // 同时产出一份 JSON 快照，供前端测试与 CI 校验使用。
    let json_path = manifest.join("../src/lib/generated/config-schema.json");
    if let Some(parent) = json_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let current_json = std::fs::read_to_string(&json_path).unwrap_or_default();
    if current_json != json {
        let _ = std::fs::write(&json_path, &json);
    }
}

/// 渲染 TypeScript 文件。
fn render_typescript(schemas: &[schema::ParamSchema]) -> String {
    let mut out = String::new();
    out.push_str("// 本文件由构建脚本自动生成，请勿手工编辑。\n");
    out.push_str("//\n");
    out.push_str("// 权威来源：src-tauri/src/config/schema.rs\n");
    out.push_str("// 重新生成：pnpm gen:schema\n");
    out.push_str("//\n");
    out.push_str("// 模型参数的 id / 类型 / 默认值 / 范围 / 下拉选项只在 Rust 侧定义一次，\n");
    out.push_str("// 这里由它生成。改参数请改 schema.rs，不要改本文件。\n\n");

    out.push_str("/** 参数值类型。决定表单渲染哪种控件。 */\n");
    out.push_str("export type ConfigValueType =\n");
    out.push_str("  | 'string'\n  | 'number'\n  | 'integer'\n  | 'boolean'\n");
    out.push_str("  | 'select'\n  | 'textArea'\n  | 'stringArray'\n\n");

    out.push_str("/** 配置作用域。优先级由低到高：system < module < user < model < workspace。 */\n");
    out.push_str("export type ConfigScope = 'system' | 'module' | 'user' | 'model' | 'workspace'\n\n");

    out.push_str("/** 下拉选项。 */\n");
    out.push_str("export interface ParamOption {\n");
    out.push_str("  value: string\n  label: string\n  description?: string\n}\n\n");

    out.push_str("/** 一个参数的完整描述。 */\n");
    out.push_str("export interface ParamSchema {\n");
    out.push_str("  id: string\n  label: string\n  description: string\n");
    out.push_str("  valueType: ConfigValueType\n  default: unknown\n");
    out.push_str("  required: boolean\n  advanced: boolean\n");
    out.push_str("  min?: number\n  max?: number\n  step?: number\n");
    out.push_str("  options: ParamOption[]\n");
    out.push_str("  /** 适用的模型格式；['*'] 表示全部适用。 */\n");
    out.push_str("  appliesTo: string[]\n");
    out.push_str("  /** 改后是否免重启即时生效。 */\n");
    out.push_str("  hotReload: boolean\n");
    out.push_str("  /** 改后是否需要重启应用或重新加载模型。 */\n");
    out.push_str("  requiresRestart: boolean\n");
    out.push_str("  scope: ConfigScope\n  group: string\n");
    out.push_str("  /** 是否敏感凭据（存系统钥匙串，不落普通配置表）。 */\n");
    out.push_str("  sensitive: boolean\n}\n\n");

    out.push_str("/** 内置的全部参数 Schema。 */\n");
    out.push_str("export const BUILTIN_PARAM_SCHEMAS: ParamSchema[] = [\n");
    for item in schemas {
        out.push_str("  {\n");
        out.push_str(&format!("    id: {},\n", ts_string(&item.id)));
        out.push_str(&format!("    label: {},\n", ts_string(&item.label)));
        out.push_str(&format!("    description: {},\n", ts_string(&item.description)));
        out.push_str(&format!(
            "    valueType: {},\n",
            ts_string(item.value_type.as_str())
        ));
        out.push_str(&format!(
            "    default: {},\n",
            ts_literal(&item.default)
        ));
        out.push_str(&format!("    required: {},\n", item.required));
        out.push_str(&format!("    advanced: {},\n", item.advanced));
        if let Some(min) = item.min {
            out.push_str(&format!("    min: {},\n", ts_number(min)));
        }
        if let Some(max) = item.max {
            out.push_str(&format!("    max: {},\n", ts_number(max)));
        }
        if let Some(step) = item.step {
            out.push_str(&format!("    step: {},\n", ts_number(step)));
        }
        if !item.options.is_empty() {
            out.push_str("    options: [\n");
            for option in &item.options {
                out.push_str(&format!(
                    "      {{ value: {}, label: {}",
                    ts_string(&option.value),
                    ts_string(&option.label)
                ));
                if let Some(description) = &option.description {
                    if !description.is_empty() {
                        out.push_str(&format!(
                            ", description: {}",
                            ts_string(description)
                        ));
                    }
                }
                out.push_str(" },\n");
            }
            out.push_str("    ],\n");
        } else {
            out.push_str("    options: [],\n");
        }
        let applies = item
            .applies_to
            .iter()
            .map(|value| ts_string(value))
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!("    appliesTo: [{applies}],\n"));
        out.push_str(&format!("    hotReload: {},\n", item.hot_reload));
        out.push_str(&format!(
            "    requiresRestart: {},\n",
            item.requires_restart
        ));
        out.push_str(&format!("    scope: {},\n", ts_string(item.scope.as_str())));
        out.push_str(&format!("    group: {},\n", ts_string(&item.group)));
        out.push_str(&format!("    sensitive: {},\n", item.sensitive));
        out.push_str("  },\n");
    }
    out.push_str("]\n\n");

    out.push_str("/** 按 id 索引的 Schema 表。 */\n");
    out.push_str(
        "export const PARAM_SCHEMA_BY_ID: Record<string, ParamSchema> = Object.fromEntries(\n",
    );
    out.push_str("  BUILTIN_PARAM_SCHEMAS.map((schema) => [schema.id, schema]),\n");
    out.push_str(")\n\n");

    out.push_str("/** 权威默认值表（由 Schema 派生）。前端禁止再写兜底常量。 */\n");
    out.push_str(
        "export const DEFAULT_PARAM_VALUES: Record<string, unknown> = Object.fromEntries(\n",
    );
    out.push_str("  BUILTIN_PARAM_SCHEMAS.map((schema) => [schema.id, schema.default]),\n");
    out.push_str(")\n\n");

    out.push_str("/** 按分组聚合的 Schema（界面分区渲染用）。 */\n");
    out.push_str(
        "export const PARAM_SCHEMAS_BY_GROUP: Record<string, ParamSchema[]> = (() => {\n",
    );
    out.push_str("  const groups: Record<string, ParamSchema[]> = {}\n");
    out.push_str("  for (const schema of BUILTIN_PARAM_SCHEMAS) {\n");
    out.push_str("    const key = schema.group || 'other'\n");
    out.push_str("    ;(groups[key] ||= []).push(schema)\n");
    out.push_str("  }\n");
    out.push_str("  return groups\n");
    out.push_str("})()\n\n");

    out.push_str("/** 取某参数的权威默认值。 */\n");
    out.push_str("export function paramDefault(id: string): unknown {\n");
    out.push_str("  return DEFAULT_PARAM_VALUES[id]\n");
    out.push_str("}\n\n");

    out.push_str("/** 取某参数的 Schema。 */\n");
    out.push_str("export function paramSchema(id: string): ParamSchema | undefined {\n");
    out.push_str("  return PARAM_SCHEMA_BY_ID[id]\n");
    out.push_str("}\n");

    out
}

/// 转义成 TS 字符串字面量。
fn ts_string(value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t");
    format!("\"{escaped}\"")
}

/// 数值字面量（整数保持整数形态）。
fn ts_number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 9.0e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

/// JSON 值转成 TS 字面量。
fn ts_literal(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Null => "null".to_string(),
        serde_json::Value::Bool(b) => b.to_string(),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(f) = n.as_f64() {
                ts_number(f)
            } else {
                "null".to_string()
            }
        }
        serde_json::Value::String(s) => ts_string(s),
        serde_json::Value::Array(items) => {
            if items.is_empty() {
                return "[]".to_string();
            }
            let parts: Vec<String> = items.iter().map(ts_literal).collect();
            format!("[{}]", parts.join(", "))
        }
        serde_json::Value::Object(map) => {
            if map.is_empty() {
                return "{}".to_string();
            }
            let parts: Vec<String> = map
                .iter()
                .map(|(key, val)| format!("{}: {}", ts_string(key), ts_literal(val)))
                .collect();
            format!("{{ {} }}", parts.join(", "))
        }
    }
}

/// 确认生成路径在项目内（防御性检查，避免写错位置）。
#[allow(dead_code)]
fn assert_inside_project(path: &Path, root: &Path) -> bool {
    path.starts_with(root)
}
