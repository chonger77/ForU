//! 内置 Agent 工具的统一展示元数据。
//!
//! 这里只描述工具「是什么、怎么展示、属于哪类操作」，**不承担权限判定**：
//! 能力白名单由各会话构造的工具定义决定，真正的写/执行权限在后端执行链路
//! （见 commands/chat.rs 的 execute_tools_with_context / exec_tool）强制校验。
//!
//! 前端可直接消费本模块生成的 JSON（见 `all_metadata_json` / `tool_metadata_json`），
//! 避免前端再维护第二套工具名称清单。

use serde::Serialize;
use serde_json::{Value, json};

/// 操作类别。用于前端归档、统计与审批卡标签，不参与授权。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolCategory {
    /// 常规只读工具（读文件、搜索、git 只读、时间/计算）。
    Read,
    /// 会改动工作区文件。
    Write,
    /// 执行本机命令。
    Run,
    /// 维护任务计划（只改变会话内的计划展示）。
    Plan,
    /// 委派只读子调查。
    Delegate,
    /// 联网检索/抓取。
    Web,
    /// 项目记忆读写。
    Memory,
    /// 语言服务器语义查询。
    Lsp,
    /// git worktree 管理（部分会改动仓库状态）。
    Worktree,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolMetadata {
    /// 与工具定义、执行分派一致的工具名。
    pub name: &'static str,
    /// 中文显示名（工具卡片、活动面板、审批卡共用）。
    pub display_name: &'static str,
    /// 操作类别。
    pub category: ToolCategory,
    /// 是否会修改数据/工作区；前端统计和检查点提示使用。
    pub mutates: bool,
    /// 是否默认需要用户审批（实际审批仍由后端按权限与会话设置决定）。
    pub requires_approval: bool,
    /// 是否进入「智能体活动」时间线。
    pub in_activity: bool,
}

/// 内置工具元数据表。所有内置工具名都在这里登记，集中避免前后端名单漂移。
pub const TOOLS: &[ToolMetadata] = &[
    ToolMetadata { name: "get_time", display_name: "获取时间", category: ToolCategory::Read, mutates: false, requires_approval: false, in_activity: true },
    ToolMetadata { name: "calculate", display_name: "计算表达式", category: ToolCategory::Read, mutates: false, requires_approval: false, in_activity: true },
    ToolMetadata { name: "web_search", display_name: "联网搜索", category: ToolCategory::Web, mutates: false, requires_approval: false, in_activity: true },
    ToolMetadata { name: "web_fetch", display_name: "抓取网页", category: ToolCategory::Web, mutates: false, requires_approval: false, in_activity: true },
    ToolMetadata { name: "update_plan", display_name: "更新计划", category: ToolCategory::Plan, mutates: false, requires_approval: false, in_activity: true },
    ToolMetadata { name: "delegate_task", display_name: "委派调查", category: ToolCategory::Delegate, mutates: false, requires_approval: false, in_activity: true },
    ToolMetadata { name: "list_files", display_name: "浏览目录", category: ToolCategory::Read, mutates: false, requires_approval: false, in_activity: true },
    ToolMetadata { name: "read_file", display_name: "读取文件", category: ToolCategory::Read, mutates: false, requires_approval: false, in_activity: true },
    ToolMetadata { name: "search_files", display_name: "搜索代码", category: ToolCategory::Read, mutates: false, requires_approval: false, in_activity: true },
    ToolMetadata { name: "code_index", display_name: "查看符号", category: ToolCategory::Read, mutates: false, requires_approval: false, in_activity: true },
    ToolMetadata { name: "find_references", display_name: "查找引用", category: ToolCategory::Read, mutates: false, requires_approval: false, in_activity: true },
    ToolMetadata { name: "read_many_files", display_name: "批量读取", category: ToolCategory::Read, mutates: false, requires_approval: false, in_activity: true },
    ToolMetadata { name: "memory_read", display_name: "读取项目记忆", category: ToolCategory::Memory, mutates: false, requires_approval: false, in_activity: true },
    ToolMetadata { name: "memory_write", display_name: "写入项目记忆", category: ToolCategory::Memory, mutates: true, requires_approval: true, in_activity: true },
    ToolMetadata { name: "git_status", display_name: "Git 状态", category: ToolCategory::Read, mutates: false, requires_approval: false, in_activity: true },
    ToolMetadata { name: "git_diff", display_name: "Git Diff", category: ToolCategory::Read, mutates: false, requires_approval: false, in_activity: true },
    ToolMetadata { name: "git_log", display_name: "提交历史", category: ToolCategory::Read, mutates: false, requires_approval: false, in_activity: true },
    ToolMetadata { name: "write_file", display_name: "写入文件", category: ToolCategory::Write, mutates: true, requires_approval: true, in_activity: true },
    ToolMetadata { name: "edit_file", display_name: "修改文件", category: ToolCategory::Write, mutates: true, requires_approval: true, in_activity: true },
    ToolMetadata { name: "apply_patch", display_name: "应用补丁", category: ToolCategory::Write, mutates: true, requires_approval: true, in_activity: true },
    ToolMetadata { name: "move_file", display_name: "移动文件", category: ToolCategory::Write, mutates: true, requires_approval: true, in_activity: true },
    ToolMetadata { name: "copy_file", display_name: "复制文件", category: ToolCategory::Write, mutates: true, requires_approval: true, in_activity: true },
    ToolMetadata { name: "make_dir", display_name: "创建目录", category: ToolCategory::Write, mutates: true, requires_approval: true, in_activity: true },
    ToolMetadata { name: "delete_file", display_name: "删除文件", category: ToolCategory::Write, mutates: true, requires_approval: true, in_activity: true },
    ToolMetadata { name: "run_command", display_name: "执行命令", category: ToolCategory::Run, mutates: true, requires_approval: true, in_activity: true },
    ToolMetadata { name: "lsp_definition", display_name: "查找定义 (LSP)", category: ToolCategory::Lsp, mutates: false, requires_approval: false, in_activity: true },
    ToolMetadata { name: "lsp_references", display_name: "查找引用 (LSP)", category: ToolCategory::Lsp, mutates: false, requires_approval: false, in_activity: true },
    ToolMetadata { name: "lsp_hover", display_name: "悬停信息 (LSP)", category: ToolCategory::Lsp, mutates: false, requires_approval: false, in_activity: true },
    ToolMetadata { name: "lsp_document_symbols", display_name: "文件符号 (LSP)", category: ToolCategory::Lsp, mutates: false, requires_approval: false, in_activity: true },
    ToolMetadata { name: "lsp_workspace_symbols", display_name: "工作区符号 (LSP)", category: ToolCategory::Lsp, mutates: false, requires_approval: false, in_activity: true },
    ToolMetadata { name: "lsp_diagnostics", display_name: "实时诊断 (LSP)", category: ToolCategory::Lsp, mutates: false, requires_approval: false, in_activity: true },
    ToolMetadata { name: "worktree_list", display_name: "列出工作树", category: ToolCategory::Worktree, mutates: false, requires_approval: false, in_activity: true },
    ToolMetadata { name: "worktree_status", display_name: "工作树状态", category: ToolCategory::Worktree, mutates: false, requires_approval: false, in_activity: true },
    ToolMetadata { name: "worktree_diff", display_name: "工作树差异", category: ToolCategory::Worktree, mutates: false, requires_approval: false, in_activity: true },
    ToolMetadata { name: "worktree_create", display_name: "创建工作树", category: ToolCategory::Worktree, mutates: true, requires_approval: true, in_activity: true },
    ToolMetadata { name: "worktree_switch", display_name: "切换工作树", category: ToolCategory::Worktree, mutates: true, requires_approval: true, in_activity: true },
    ToolMetadata { name: "worktree_merge", display_name: "合并工作树", category: ToolCategory::Worktree, mutates: true, requires_approval: true, in_activity: true },
    ToolMetadata { name: "worktree_remove", display_name: "删除工作树", category: ToolCategory::Worktree, mutates: true, requires_approval: true, in_activity: true },
];

/// 查找单个工具的元数据；MCP 等动态工具不在表内，返回 None。
pub fn get(name: &str) -> Option<&'static ToolMetadata> {
    TOOLS.iter().find(|tool| tool.name == name)
}

/// 序列化为现有事件链路可直接携带的 JSON 数组。
pub fn all_metadata_json() -> Value {
    json!(TOOLS)
}

/// 序列化单个工具元数据，供 tool_entry / toolCallsJson 内嵌。
pub fn tool_metadata_json(name: &str) -> Value {
    match get(name) {
        Some(tool) => json!(tool),
        None => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_is_unique_and_serializes_camel_case() {
        let mut names = std::collections::HashSet::new();
        for tool in TOOLS {
            assert!(names.insert(tool.name), "duplicate tool name: {}", tool.name);
        }
        let value = all_metadata_json();
        let first = value[0].as_object().unwrap();
        for key in ["name", "displayName", "category", "mutates", "requiresApproval", "inActivity"] {
            assert!(first.contains_key(key), "missing field {key}");
        }
    }

    #[test]
    fn dynamic_mcp_tools_are_unknown() {
        assert!(get("mcp__server__tool").is_none());
        assert!(tool_metadata_json("mcp__server__tool").is_null());
        assert_eq!(get("memory_write").unwrap().category, ToolCategory::Memory);
    }
}
