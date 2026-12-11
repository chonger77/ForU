//! 孤儿进程回收：启动时清理上次残留的 sidecar，用户一键关停时清理所有本应用模型进程。

use std::path::Path;
use std::time::Duration;

use sysinfo::System;

use crate::engine::sidecar::{process_alive, process_command, send_signal};

/// 判断命令行是否属于「本应用启动的推理进程」。
///
/// 必须同时满足两个条件，避免误杀用户自己的 Python / 其它应用的 llama-server：
/// 1. 命令行包含本应用数据目录（模型路径或 runtime 路径）；
/// 2. 命令行/进程名含已知推理后端标记。
pub fn is_owned_inference_command(command: &str, data_dir_marker: &str) -> bool {
    if data_dir_marker.is_empty() || !command.contains(data_dir_marker) {
        return false;
    }
    command.contains("llama-server")
        || command.contains("mlx_lm.server")
        || command.contains("mlx_lm")
        || command.contains("mistralrs")
        || command.contains("mistral-server")
        || command.contains("onnx_bridge.py")
        || command.contains("onnxruntime")
}

fn process_command_string(process: &sysinfo::Process) -> String {
    let args = process
        .cmd()
        .iter()
        .map(|part| part.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");
    format!("{} {}", process.name().to_string_lossy(), args)
}

fn owned_inference_pids(data_dir: &Path) -> Vec<u32> {
    let marker = data_dir.to_string_lossy().to_string();
    let self_pid = std::process::id();
    let system = System::new_all();
    system
        .processes()
        .iter()
        .filter_map(|(pid, process)| {
            let pid = pid.as_u32();
            if pid == self_pid {
                return None;
            }
            let command = process_command_string(process);
            is_owned_inference_command(&command, &marker).then_some(pid)
        })
        .collect()
}

/// 启动时调用。只回收确认属于推理进程的 pid，避免误杀。
pub fn reap_orphans(pid_file: &Path) {
    let Ok(text) = std::fs::read_to_string(pid_file) else {
        return;
    };
    let Ok(pid) = text.trim().parse::<u32>() else {
        let _ = std::fs::remove_file(pid_file);
        return;
    };
    if !process_alive(pid) {
        let _ = std::fs::remove_file(pid_file);
        return;
    }
    let command = process_command(pid);
    // 与全局回收同一口径：数据目录 + 明确后端标记双条件。
    // 旧实现把裸 `python` 当白名单，pid 被系统复用后会杀掉用户的 Jupyter/脚本。
    // pid 文件位于 data_dir 下，其父目录即 marker。
    let data_dir = pid_file.parent().unwrap_or_else(|| std::path::Path::new(""));
    let marker = data_dir.to_string_lossy().to_string();
    if !is_owned_inference_command(&command, &marker) {
        log::warn!("pid {pid} 仍存活但不像推理进程（{command}），跳过回收");
        let _ = std::fs::remove_file(pid_file);
        return;
    }
    log::info!("回收残留 sidecar pid={pid} ({command})");
    send_signal(pid, "TERM");
    std::thread::sleep(Duration::from_millis(1500));
    if process_alive(pid) {
        send_signal(pid, "KILL");
    }
    let _ = std::fs::remove_file(pid_file);
}

/// 一键关停 / 退出时调用：回收**所有**本应用推理进程，包括：
/// - 已脱离当前 EngineManager 槽位的 watchdog 残留；
/// - 单 pid 文件被覆盖后失去记录的旧进程；
/// - 其它 ForU 实例（GUI / CLI serve）遗留的进程。
///
/// 返回发出 TERM 的进程数量。先 TERM，1.2s 后对仍存活者补 KILL；
/// 只匹配数据目录 + 后端标记双条件，不会误杀无关的 Python。
pub fn reap_all_owned(data_dir: &Path) -> usize {
    let targets = owned_inference_pids(data_dir);
    if targets.is_empty() {
        return 0;
    }
    for pid in &targets {
        log::info!("一键关停：回收残留推理进程 pid={pid}");
        send_signal(*pid, "TERM");
    }
    std::thread::sleep(Duration::from_millis(1200));
    for pid in owned_inference_pids(data_dir) {
        if targets.contains(&pid) && process_alive(pid) {
            log::warn!("残留推理进程未响应 TERM，补发 KILL: pid={pid}");
            send_signal(pid, "KILL");
        }
    }
    targets.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MARKER: &str = "/Users/me/.foru";

    #[test]
    fn owned_command_requires_both_marker_and_backend() {
        let mlx = "/opt/homebrew/Python .../mlx_lm.server --model /Users/me/.foru/models/Qwen3.5-9B-MLX-4bit";
        assert!(is_owned_inference_command(mlx, MARKER));
        let llama = "/Users/me/.foru/resources/engine/llama/llama-server --model /Users/me/.foru/models/q.gguf";
        assert!(is_owned_inference_command(llama, MARKER));
        let onnx = "python /Users/me/.foru/runtime/onnx_bridge.py";
        assert!(is_owned_inference_command(onnx, MARKER));

        // 只有数据目录但没有后端标记：不能杀。
        assert!(!is_owned_inference_command("python /Users/me/.foru/scripts/foo.py", MARKER));
        // 有后端标记但不属于本应用：不能杀。
        assert!(!is_owned_inference_command(
            "/other/app/llama-server --model /Volumes/other/model.gguf",
            MARKER
        ));
        // 空 marker 关闭整条路径的安全闸门。
        assert!(!is_owned_inference_command(mlx, ""));
    }
}
