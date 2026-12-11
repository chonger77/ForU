//! ForU 命令行二进制入口（`foru serve` / `foru launch ...`）。
//!
//! 与 GUI 二进制共享 `app_lib` 的全部逻辑（引擎、API 服务、配置），
//! 只是不构建 Tauri 窗口。

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = app_lib::run_cli(args);
    std::process::exit(code);
}
