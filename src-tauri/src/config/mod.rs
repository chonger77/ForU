//! 配置中心：统一配置的读取、写入、校验、分层解析与凭据管理。
//!
//! 分层优先级（低 → 高）：`System < Module < User < Model < Workspace`。
//! 业务模块一律通过本模块访问配置，不再各自实现一套 KV 存储。
//!
//! 子模块职责：
//! - `schema`：参数定义的**唯一权威来源**（Rust 侧），前端 TS 类型由它生成。
//! - `service`：配置读写、校验、分层解析、历史与导入导出。
//! - `secrets`：敏感凭据存系统钥匙串，数据库只存引用。

pub mod schema;
pub mod secrets;
pub mod service;

