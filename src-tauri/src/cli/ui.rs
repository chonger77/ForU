//! CLI 终端呈现：进度指示器与轻量文本样式。
//!
//! 设计约束：
//! - 只在 stdout 真的是 TTY 时输出动画/ANSI，管道重定向时保持纯净文本；
//! - 样式按片段闭合（`\x1b[2m…\x1b[0m`），进程被 Ctrl+C 强杀也不会留下半开状态；
//! - 动画线程由 `Drop` 兜底停止，任何错误路径都不会遗留后台线程或残留光标行。

use std::io::{self, IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// stdout 是否连接到终端。样式与动画都以此为准（stdin 可能是管道）。
pub fn is_tty() -> bool {
    io::stdout().is_terminal()
}

/// 暗色（次要信息）包裹；非 TTY 时原样返回。
pub fn dim(text: &str, tty: bool) -> String {
    if tty {
        format!("\x1b[2m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

/// 清掉当前行并回到行首。
const CLEAR_LINE: &str = "\r\x1b[2K";

/// 长时间操作的进度指示器。非 TTY 时退化为一行静态提示。
pub struct Spinner {
    stop: Arc<AtomicBool>,
    label: Arc<Mutex<String>>,
    handle: Option<JoinHandle<()>>,
    started: Instant,
}

impl Spinner {
    /// 启动进度动画。调用方在长时间操作结束后应显式 `finish()` 以打印耗时。
    pub fn start(label: impl Into<String>) -> Self {
        let tty = is_tty();
        let stop = Arc::new(AtomicBool::new(false));
        let label = Arc::new(Mutex::new(label.into()));
        let handle = if tty {
            let stop = Arc::clone(&stop);
            let label = Arc::clone(&label);
            Some(thread::spawn(move || {
                let frames = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
                let mut index = 0usize;
                while !stop.load(Ordering::Relaxed) {
                    let text = label.lock().map(|v| v.clone()).unwrap_or_default();
                    print!("{CLEAR_LINE}\x1b[2m{} {}\x1b[0m", frames[index % frames.len()], text);
                    let _ = io::stdout().flush();
                    index += 1;
                    thread::sleep(Duration::from_millis(90));
                }
                print!("{CLEAR_LINE}");
                let _ = io::stdout().flush();
            }))
        } else {
            println!("{}…", label.lock().map(|v| v.clone()).unwrap_or_default());
            None
        };
        Self {
            stop,
            label,
            handle,
            started: Instant::now(),
        }
    }

    /// 更新提示文案（例如从「正在切换模型」变成「正在等待模型加载」）。
    pub fn set_label(&self, label: impl Into<String>) {
        let next = label.into();
        if let Ok(mut current) = self.label.lock() {
            *current = next;
        }
    }

    /// 停止动画并返回经过的时间。
    pub fn finish(mut self) -> Duration {
        self.stop_and_join();
        self.started.elapsed()
    }

    fn stop_and_join(&mut self) {
        if self.handle.is_none() {
            return;
        }
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for Spinner {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dim_is_noop_without_tty() {
        assert_eq!(dim("思考中", false), "思考中");
    }

    #[test]
    fn dim_wraps_with_reset_when_tty() {
        assert_eq!(dim("思考中", true), "\x1b[2m思考中\x1b[0m");
    }
}
