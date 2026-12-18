//! 孤儿进程回收：启动时清理上次残留的 sidecar，用户一键关停时清理所有本应用模型进程。

use std::path::Path;
use std::time::Duration;

use sysinfo::System;

use crate::engine::sidecar::{process_alive, send_signal};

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
        // Qwen3.5-9B-MLX 等多模态模型走 mlx_vlm.server（venv_mlx_vlm_server）。
        // 旧白名单漏了它，导致退出时 reap_all_owned 认不出 VLM 推理进程，
        // 进程残留、端口不放——正是「假卸载」的直接根因之一。
        || command.contains("mlx_vlm.server")
        || command.contains("mlx_vlm")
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

/// 读取指定 PID 的完整命令行（进程名 + 参数），用于所有权判定。
///
/// 不能用 sidecar::process_command：它底层是 `ps -o comm=`，macOS 上只返回
/// 可执行文件名（如 `Python` / `llama-ser`），既不含数据目录 marker，也不含
/// `mlx_vlm.server` 这类后端全名。旧实现拿它去匹配 is_owned_inference_command
/// 必然失败 → 启动孤儿回收直接跳过并删掉 pid 文件，残留进程永远不被回收。
/// 这里改用与 reap_all_owned 相同的 sysinfo 全命令行口径。
fn command_line_for_pid(pid: u32) -> Option<String> {
    let system = System::new_all();
    system
        .process(sysinfo::Pid::from_u32(pid))
        .map(process_command_string)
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
    let Some(command) = command_line_for_pid(pid) else {
        // 进程在「存活检查」与「读取命令行」之间退出了，属正常竞态：删 pid 文件返回。
        let _ = std::fs::remove_file(pid_file);
        return;
    };
    // 与全局回收同一口径：数据目录 + 明确后端标记双条件。
    // 旧实现把裸 `python` 当白名单，pid 被系统复用后会杀掉用户的 Jupyter/脚本；
    // 后来改用 `ps -o comm=` 又只剩进程名、永远匹配不到后端标记。两者都错，
    // 现在用 sysinfo 的完整命令行，双条件才真正生效。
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

/// 启动时调用：回收上次会话遗留的本应用推理进程。
///
/// 两步缺一不可：
/// 1. `reap_orphans` 按 pid 文件精确回收（pid 文件仍有效时的快路径，带完整命令行校验）；
/// 2. `reap_all_owned` 全量扫描兜底——覆盖「pid 文件被覆盖/清空/丢失，但进程已成为
///    孤儿（PPID=1）仍占几 GB 内存」的情况。
///
/// 现场教训（P5.2 紧急问题）：`engine.pid` 是**单一共享文件**，每加载一个模型就覆盖、
/// 每停止一个模型就删除。用户先加载 Qwen（mlx_vlm，PID 13963 / 端口 59577），
/// 又加载并停止 Spark 后，pid 文件里已无 13963 的记录；该进程父进程退出后成为孤儿
/// 常驻，占用约 6GB。旧启动路径只调 `reap_orphans`，读空 pid 文件直接返回，
/// 于是残留进程跨多次重启存活。全量扫描只匹配「数据目录 marker + 后端标记」双条件，
/// 不会误杀外部 Ollama / LM Studio / 用户的 Python 服务。
///
/// 返回全量扫描回收的进程数。
pub fn reap_startup(pid_file: &Path, data_dir: &Path) -> usize {
    reap_orphans(pid_file);
    reap_all_owned(data_dir)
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

        // P5.2 回归：Qwen3.5-9B-MLX 等多模态模型走 mlx_vlm.server。
        // 旧白名单只有 mlx_lm，漏掉它 → 退出时 reap_all_owned 认不出 VLM 进程，
        // 进程与端口残留（现场实测 PID 13963 / 端口 59577 跨会话存活）。
        let mlx_vlm = "/Users/me/.foru/runtime/mlx-venv/bin/mlx_vlm.server --model /Users/me/.foru/models/Qwen3.5-9B-MLX-4bit --port 59577";
        assert!(
            is_owned_inference_command(mlx_vlm, MARKER),
            "mlx_vlm.server 必须被识别为本应用推理进程，否则退出后残留"
        );
        // 同样不能误杀外部的 mlx_vlm（无本应用数据目录 marker）。
        assert!(!is_owned_inference_command(
            "/opt/other/bin/mlx_vlm.server --model /Volumes/other/qwen",
            MARKER
        ));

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

    /// 真实进程级验证：reap_all_owned 只回收带 marker 的自有进程，
    /// 不误杀命令行不含 marker 的外部服务进程。
    /// 使用独立临时 marker，与真实 ~/.foru 完全隔离，绝不触碰 app 进程。
    #[test]
    #[cfg(unix)]
    fn reap_all_owned_kills_only_flagged_processes() {
        use std::process::{Child, Command, Stdio};
        use std::time::{Duration, Instant};

        fn spawn_sleeper(extra_arg: &str) -> Child {
            Command::new("python3")
                .arg("-c")
                .arg("import time; time.sleep(20)")
                .arg(extra_arg)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn python sleeper")
        }
        // 用 Child::try_wait 判断真实退出（kill -0 对僵尸仍返回成功，会误判）。
        fn exited(child: &mut Child) -> bool {
            matches!(child.try_wait(), Ok(Some(_)))
        }

        let marker_dir = format!(
            "/tmp/foru-reaper-e2e-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis()
        );
        std::fs::create_dir_all(&marker_dir).expect("create marker dir");

        // 自有替身：命令行同时含 marker 与 llama-server 标记。
        let mut owned = spawn_sleeper(&format!(
            "{marker_dir}/runtime/llama-server --model {marker_dir}/m.gguf"
        ));
        let owned_pid = owned.id();
        // 外部替身：命令行不含 marker。
        let mut external = spawn_sleeper("/other/app/llama-server --model /Volumes/other/m.gguf");
        assert!(!exited(&mut owned) && !exited(&mut external), "替身进程未启动");

        let reaped = super::reap_all_owned(std::path::Path::new(&marker_dir));

        let deadline = Instant::now() + Duration::from_secs(3);
        while !exited(&mut owned) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }

        assert!(reaped >= 1, "应回收至少一个自有进程，实际 {reaped}");
        // owned 替身必须已退出；external 替身必须仍在运行。
        assert!(exited(&mut owned), "自有进程 pid={owned_pid} 未被回收");
        assert!(!exited(&mut external), "外部服务被误杀");

        // 清理：杀掉外部替身并移除临时目录。
        let _ = external.kill();
        let _ = external.wait();
        let _ = std::fs::remove_dir_all(&marker_dir);
    }

    /// 真实进程级回归：启动孤儿回收必须读**完整命令行**判定所有权。
    /// 旧实现用 `ps -o comm=` 只拿到进程名（Python/llama-ser），双条件永远不成立，
    /// 于是 pid 文件被删、残留进程继续占用端口/显存。本测试用真实 mlx_vlm 替身，
    /// 验证 reap_orphans 能回收它；同时验证无 marker 的外部替身不受影响。
    #[test]
    #[cfg(unix)]
    fn reap_orphans_kills_mlx_vlm_by_full_command_line() {
        use std::process::{Child, Command, Stdio};
        use std::time::{Duration, Instant};

        fn spawn_sleeper(extra_arg: &str) -> Child {
            Command::new("python3")
                .arg("-c")
                .arg("import time; time.sleep(20)")
                .arg(extra_arg)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn python sleeper")
        }
        fn exited(child: &mut Child) -> bool {
            matches!(child.try_wait(), Ok(Some(_)))
        }

        let marker_dir = format!(
            "/tmp/foru-reap-orphan-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis()
        );
        std::fs::create_dir_all(&marker_dir).expect("create marker dir");

        // 自有替身：完整命令行含 marker + mlx_vlm.server（正是旧实现漏掉的后端）。
        let mut owned = spawn_sleeper(&format!(
            "{marker_dir}/runtime/mlx-venv/bin/mlx_vlm.server --model {marker_dir}/models/qwen"
        ));
        let owned_pid = owned.id();
        // pid 文件位于 marker_dir 下，其父目录即 marker。
        let pid_file = std::path::Path::new(&marker_dir).join("engine.pid");
        std::fs::write(&pid_file, owned_pid.to_string()).expect("write pid file");

        assert!(!exited(&mut owned), "替身进程未启动");
        super::reap_orphans(&pid_file);

        let deadline = Instant::now() + Duration::from_secs(4);
        while !exited(&mut owned) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }

        assert!(exited(&mut owned), "reap_orphans 未回收 mlx_vlm 残留 pid={owned_pid}");
        assert!(!pid_file.exists(), "回收后应删除 pid 文件");

        let _ = std::fs::remove_dir_all(&marker_dir);
    }

    /// 真实进程级回归（P5.2 紧急问题现场复现）：pid 文件已被覆盖/删除（空文件），
    /// 但带 marker 的 mlx_vlm 推理进程仍存活（父进程已退出 → PPID=1 孤儿）。
    ///
    /// 旧启动路径只调 reap_orphans，读空 pid 文件立即返回 → 孤儿永久残留、占 6GB。
    /// 本测试验证 reap_startup 的全量扫描兜底一定能回收它；同时验证无 marker 的
    /// 外部推理进程不受影响。
    #[test]
    #[cfg(unix)]
    fn reap_startup_reaps_orphan_with_stale_pid_file() {
        use std::process::{Child, Command, Stdio};
        use std::time::{Duration, Instant};

        fn spawn_sleeper(extra_arg: &str) -> Child {
            Command::new("python3")
                .arg("-c")
                .arg("import time; time.sleep(20)")
                .arg(extra_arg)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn python sleeper")
        }
        fn exited(child: &mut Child) -> bool {
            matches!(child.try_wait(), Ok(Some(_)))
        }

        let marker_dir = format!(
            "/tmp/foru-reap-startup-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis()
        );
        std::fs::create_dir_all(&marker_dir).expect("create marker dir");

        // 自有孤儿替身：命令行含 marker + mlx_vlm.server，但 pid 文件里没有它。
        let mut owned = spawn_sleeper(&format!(
            "{marker_dir}/runtime/mlx-venv/bin/mlx_vlm.server --model {marker_dir}/models/qwen --port 59577"
        ));
        let owned_pid = owned.id();
        // 外部替身：命令行不含 marker，必须存活。
        let mut external = spawn_sleeper("/opt/other/mlx_vlm.server --model /Volumes/other/qwen");
        // 模拟现场：pid 文件存在但为空（已被后续模型加载/停止清空）。
        let pid_file = std::path::Path::new(&marker_dir).join("engine.pid");
        std::fs::write(&pid_file, "").expect("write empty pid file");

        assert!(!exited(&mut owned) && !exited(&mut external), "替身进程未启动");
        super::reap_startup(&pid_file, std::path::Path::new(&marker_dir));

        let deadline = Instant::now() + Duration::from_secs(4);
        while !exited(&mut owned) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }

        assert!(
            exited(&mut owned),
            "reap_startup 全量扫描未回收孤儿 pid={owned_pid}（空 pid 文件场景）"
        );
        assert!(!exited(&mut external), "外部 mlx_vlm 服务被误杀");

        let _ = external.kill();
        let _ = external.wait();
        let _ = std::fs::remove_dir_all(&marker_dir);
    }
}
