//! `foru run` 的终端行编辑器。
//!
//! 过去的 REPL 直接用 `read_line`（TTY 的 canonical 模式），方向键不会被
//! 终端驱动解释，而是把 `ESC [ D` 三个字节塞进输入缓冲：屏幕上出现 `^[D`，
//! 退格又只能一个字节一个字节地删，中文场景下就会留下"永远删不掉"的残片。
//!
//! 这里在 TTY 上切换到 raw 模式，自己维护字符缓冲、光标和历史：
//! - 左/右按字符移动（中文按一个字处理），Home/End、Ctrl+A/E/B/F；
//! - 上/下浏览本次会话历史，Ctrl+U/K/W 删除片段；
//! - UTF-8 多字节字符与括号粘贴（bracketed paste）；
//! - 任何退出路径都由 RAII 恢复终端属性，绝不把用户终端留在 raw 模式。
//!
//! 非 TTY（管道/CI）沿用逐行读取，保持可脚本化。

use std::io::{self, BufRead, IsTerminal, Write};
#[cfg(not(unix))]
use std::io::Read;

/// 一次读取的结果。
pub enum ReadOutcome {
    /// 用户提交的一行（不含换行符）。
    Line(String),
    /// Ctrl+D / EOF。
    Eof,
    /// Ctrl+C（终端已恢复，调用方干净退出即可）。
    Interrupted,
}

/// 会话内行历史；不落盘，避免把敏感提问写入文件。
const MAX_HISTORY: usize = 200;

pub struct LineEditor {
    history: Vec<String>,
    /// 正在浏览历史时的下标；None 表示正在编辑新行。
    history_index: Option<usize>,
    /// 进入历史浏览前正在编辑的内容，按 Down 回到末尾时恢复。
    draft: String,
}

impl Default for LineEditor {
    fn default() -> Self {
        Self::new()
    }
}

impl LineEditor {
    pub fn new() -> Self {
        Self {
            history: Vec::new(),
            history_index: None,
            draft: String::new(),
        }
    }

    /// 读取一行。TTY 下启用 raw 模式；非 TTY 下退化为普通逐行读取。
    pub fn read(&mut self, prompt: &str) -> io::Result<ReadOutcome> {
        let tty = io::stdin().is_terminal() && io::stdout().is_terminal();
        if !tty {
            return self.read_plain();
        }
        print!("{prompt}");
        io::stdout().flush()?;

        let raw = RawMode::enter()?;
        // 让支持括号粘贴的终端把整段粘贴作为一次输入，而不是逐字符触发快捷键。
        // 保存光标锚点：长输入换行后也能回到首行重绘，不会残留残影。
        print!("\x1b[?2004h\x1b[s");
        let _ = io::stdout().flush();

        let outcome = self.read_raw(prompt);
        // 无论成功、EOF 还是错误，都关掉括号粘贴并把光标放到下一行开头。
        print!("\x1b[u\x1b[?2004l\r\n");
        let _ = io::stdout().flush();
        drop(raw);
        outcome
    }

    fn read_plain(&mut self) -> io::Result<ReadOutcome> {
        let mut line = String::new();
        let n = io::stdin().lock().read_line(&mut line)?;
        if n == 0 {
            return Ok(ReadOutcome::Eof);
        }
        while line.ends_with(['\r', '\n']) {
            line.pop();
        }
        Ok(ReadOutcome::Line(line))
    }

    fn read_raw(&mut self, prompt: &str) -> io::Result<ReadOutcome> {
        let mut buf: Vec<char> = Vec::new();
        let mut cursor = 0usize;
        let mut pasting = false;
        let mut utf8_pending: Vec<u8> = Vec::new();
        let mut paste_buf: Vec<u8> = Vec::new();

        render(prompt, &buf, cursor);
        loop {
            let Some(byte) = read_byte_timeout(None) else {
                continue;
            };
            if pasting {
                if byte == 0x1b {
                    match parse_escape() {
                        Some(Escape::PasteEnd) => {
                            // 整段解码后再插入：单个 paste 事件里多字节字符不会被拆散。
                            let text = String::from_utf8_lossy(&paste_buf)
                                .replace('\r', "")
                                .replace('\n', " ");
                            insert_str(&mut buf, &mut cursor, &text);
                            paste_buf.clear();
                            pasting = false;
                            render(prompt, &buf, cursor);
                        }
                        // 粘贴内容里的普通方向键序列原样插入，避免吞掉用户文本。
                        Some(Escape::PasteStart) => {}
                        _ => paste_buf.push(0x1b),
                    }
                    continue;
                }
                paste_buf.push(byte);
                continue;
            }

            // 控制键到来时丢弃未完成的 UTF-8 片段，避免和后续字节拼成乱码。
            if byte < 0x20 {
                utf8_pending.clear();
            }
            match byte {
                b'\r' | b'\n' => {
                    let line: String = buf.iter().collect();
                    if !line.trim().is_empty() {
                        if self.history.last().map(String::as_str) != Some(line.as_str()) {
                            self.history.push(line.clone());
                            if self.history.len() > MAX_HISTORY {
                                self.history.remove(0);
                            }
                        }
                    }
                    self.history_index = None;
                    self.draft.clear();
                    return Ok(ReadOutcome::Line(line));
                }
                0x03 => {
                    // Ctrl+C：^C 提示由外层统一补换行。
                    print!("^C");
                    return Ok(ReadOutcome::Interrupted);
                }
                0x04 => {
                    if buf.is_empty() {
                        return Ok(ReadOutcome::Eof);
                    }
                    delete_at(&mut buf, &mut cursor);
                    render(prompt, &buf, cursor);
                }
                0x01 => {
                    cursor = 0;
                    render(prompt, &buf, cursor);
                }
                0x05 => {
                    cursor = buf.len();
                    render(prompt, &buf, cursor);
                }
                0x02 => {
                    if cursor > 0 {
                        cursor -= 1;
                        render(prompt, &buf, cursor);
                    }
                }
                0x06 => {
                    if cursor < buf.len() {
                        cursor += 1;
                        render(prompt, &buf, cursor);
                    }
                }
                0x0b => {
                    buf.truncate(cursor);
                    render(prompt, &buf, cursor);
                }
                0x15 => {
                    buf.drain(..cursor);
                    cursor = 0;
                    render(prompt, &buf, cursor);
                }
                0x17 => {
                    let start = word_start(&buf, cursor);
                    buf.drain(start..cursor);
                    cursor = start;
                    render(prompt, &buf, cursor);
                }
                0x0c => {
                    print!("\x1b[2J\x1b[H");
                    render(prompt, &buf, cursor);
                }
                0x08 | 0x7f => {
                    if cursor > 0 {
                        cursor -= 1;
                        buf.remove(cursor);
                        render(prompt, &buf, cursor);
                    }
                }
                0x1b => match parse_escape() {
                    Some(Escape::Left) => {
                        if cursor > 0 {
                            cursor -= 1;
                            render(prompt, &buf, cursor);
                        }
                    }
                    Some(Escape::Right) => {
                        if cursor < buf.len() {
                            cursor += 1;
                            render(prompt, &buf, cursor);
                        }
                    }
                    Some(Escape::Up) => {
                        if self.history.is_empty() {
                            continue;
                        }
                        if self.history_index.is_none() {
                            self.draft = buf.iter().collect();
                            self.history_index = Some(self.history.len() - 1);
                        } else if let Some(index) = self.history_index {
                            self.history_index = Some(index.saturating_sub(1));
                        }
                        load_history(&mut buf, &mut cursor, &self.history, self.history_index);
                        render(prompt, &buf, cursor);
                    }
                    Some(Escape::Down) => {
                        let Some(index) = self.history_index else {
                            continue;
                        };
                        if index + 1 >= self.history.len() {
                            self.history_index = None;
                            buf = self.draft.chars().collect();
                        } else {
                            self.history_index = Some(index + 1);
                            load_history(&mut buf, &mut cursor, &self.history, self.history_index);
                        }
                        cursor = buf.len();
                        render(prompt, &buf, cursor);
                    }
                    Some(Escape::Home) => {
                        cursor = 0;
                        render(prompt, &buf, cursor);
                    }
                    Some(Escape::End) => {
                        cursor = buf.len();
                        render(prompt, &buf, cursor);
                    }
                    Some(Escape::Delete) => {
                        delete_at(&mut buf, &mut cursor);
                        render(prompt, &buf, cursor);
                    }
                    Some(Escape::PasteStart) => pasting = true,
                    Some(Escape::PasteEnd) => {}
                    None => {}
                },
                // 增量 UTF-8 解码：字节可能跨多次 read 到达（中文/emoji 常见）。
                b if b >= 0x20 => {
                    utf8_pending.push(b);
                    if let Some(text) = decode_pending(&mut utf8_pending) {
                        insert_str(&mut buf, &mut cursor, &text);
                        render(prompt, &buf, cursor);
                    }
                }
                _ => {}
            }
        }
    }
}

/// 把历史行写入缓冲并把光标放到末尾。
fn load_history(
    buf: &mut Vec<char>,
    cursor: &mut usize,
    history: &[String],
    index: Option<usize>,
) {
    *buf = index
        .and_then(|i| history.get(i))
        .map(|line| line.chars().collect())
        .unwrap_or_default();
    *cursor = buf.len();
}

fn insert_char(buf: &mut Vec<char>, cursor: &mut usize, ch: char) {
    buf.insert(*cursor, ch);
    *cursor += 1;
}

fn insert_str(buf: &mut Vec<char>, cursor: &mut usize, text: &str) {
    for ch in text.chars() {
        insert_char(buf, cursor, ch);
    }
}

fn delete_at(buf: &mut Vec<char>, cursor: &mut usize) {
    if *cursor < buf.len() {
        buf.remove(*cursor);
    }
}

/// Ctrl+W 的删除起点：先吃掉尾部空白，再吃掉一个词。
fn word_start(buf: &[char], cursor: usize) -> usize {
    let mut start = cursor;
    while start > 0 && buf[start - 1].is_whitespace() {
        start -= 1;
    }
    while start > 0 && !buf[start - 1].is_whitespace() {
        start -= 1;
    }
    start
}

/// 增量 UTF-8 解码：返回本次可以插入的完整文本。
/// 序列未结束时返回 None 并保留缓冲；非法序列跳过错误字节，不会污染输入。
fn decode_pending(pending: &mut Vec<u8>) -> Option<String> {
    match std::str::from_utf8(pending) {
        Ok(text) => {
            let decoded = text.to_string();
            pending.clear();
            Some(decoded)
        }
        Err(err) if err.error_len().is_none() => None, // 序列尚未收齐
        Err(err) => {
            let bad = err.valid_up_to() + err.error_len().unwrap_or(1);
            pending.drain(..bad.min(pending.len()));
            None
        }
    }
}

/// 重绘当前行：回到锚点清空下方内容，重新输出提示符与缓冲，再把光标
/// 移回编辑位置。按终端列宽计算行列，超长输入换行时也不会留下残影。
fn render(prompt: &str, buf: &[char], cursor: usize) {
    let line: String = buf.iter().collect();
    let tail_byte = line
        .char_indices()
        .nth(cursor)
        .map(|(index, _)| index)
        .unwrap_or(line.len());
    print!("\x1b[u\x1b[0J{prompt}{line}");

    let cols = terminal_cols();
    let prompt_width = display_width(prompt);
    let line_width = display_width(&line);
    let prefix_width = display_width(&line[..tail_byte]);
    let end = prompt_width + line_width;
    let current = prompt_width + prefix_width;
    let (end_row, end_col) = (end / cols, end % cols);
    let (cur_row, cur_col) = (current / cols, current % cols);
    if end_row > cur_row {
        print!("\x1b[{}A", end_row - cur_row);
    }
    if end_col > cur_col {
        print!("\x1b[{}D", end_col - cur_col);
    } else if end_col < cur_col {
        // 上移后列号变小：回到行首再右移到目标列。
        print!("\r\x1b[{cur_col}C");
    }
    let _ = io::stdout().flush();
}

/// 终端列宽；拿不到（管道/异常 TTY）时按 80 列保守处理。
#[cfg(unix)]
fn terminal_cols() -> usize {
    let mut winsize: libc::winsize = unsafe { std::mem::zeroed() };
    // SAFETY: winsize 是栈上有效结构，STDOUT_FILENO 是标准输出。
    if unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut winsize) } == 0
        && winsize.ws_col > 0
    {
        usize::from(winsize.ws_col)
    } else {
        80
    }
}

#[cfg(not(unix))]
fn terminal_cols() -> usize {
    80
}

/// 终端显示宽度：CJK 与常见 emoji 占 2 列，组合音标占 0 列。
/// 这样中文输入时左右移动光标才不会错位。
fn char_width(ch: char) -> usize {
    let c = ch as u32;
    if c < 0x20 || (0x7f..0xa0).contains(&c) {
        return 0;
    }
    if (0x0300..=0x036f).contains(&c)
        || (0x1ab0..=0x1aff).contains(&c)
        || (0x1dc0..=0x1dff).contains(&c)
        || (0x20d0..=0x20ff).contains(&c)
        || (0xfe20..=0xfe2f).contains(&c)
    {
        return 0;
    }
    if (0x1100..=0x115f).contains(&c)
        || (0x2329..=0x232a).contains(&c)
        || (0x2e80..=0xa4cf).contains(&c)
        || (0xac00..=0xd7a3).contains(&c)
        || (0xf900..=0xfaff).contains(&c)
        || (0xfe10..=0xfe19).contains(&c)
        || (0xfe30..=0xfe6f).contains(&c)
        || (0xff00..=0xff60).contains(&c)
        || (0xffe0..=0xffe6).contains(&c)
        || (0x1f300..=0x1faff).contains(&c)
        || (0x20000..=0x3fffd).contains(&c)
    {
        return 2;
    }
    1
}

fn display_width(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

#[derive(Debug, PartialEq, Eq)]
enum Escape {
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    Delete,
    PasteStart,
    PasteEnd,
}

/// 读取一个转义序列。用短超时避免用户单独按 Esc 时永久阻塞。
fn parse_escape() -> Option<Escape> {
    let first = read_byte_timeout(Some(80))?;
    match first {
        b'[' => {
            let second = read_byte_timeout(Some(80))?;
            match second {
                b'A' => Some(Escape::Up),
                b'B' => Some(Escape::Down),
                b'C' => Some(Escape::Right),
                b'D' => Some(Escape::Left),
                b'H' => Some(Escape::Home),
                b'F' => Some(Escape::End),
                b'1' | b'4' | b'7' | b'8' => {
                    let third = read_byte_timeout(Some(80))?;
                    if third != b'~' {
                        return None;
                    }
                    Some(match second {
                        b'1' | b'7' => Escape::Home,
                        b'4' | b'8' => Escape::End,
                        _ => unreachable!(),
                    })
                }
                b'3' | b'5' | b'6' => {
                    let third = read_byte_timeout(Some(80))?;
                    if third == b'~' && second == b'3' {
                        Some(Escape::Delete)
                    } else {
                        None
                    }
                }
                b'2' => paste_kind(),
                _ => None,
            }
        }
        b'O' => match read_byte_timeout(Some(80))? {
            b'A' => Some(Escape::Up),
            b'B' => Some(Escape::Down),
            b'C' => Some(Escape::Right),
            b'D' => Some(Escape::Left),
            b'H' => Some(Escape::Home),
            b'F' => Some(Escape::End),
            _ => None,
        },
        // ESC [ 200~ / 201~：某些终端发送 ESC[200~，这里兼容以 '2' 直接开头的情况。
        b'0'..=b'9' => {
            let mut digits = vec![first];
            while digits.len() < 4 {
                let Some(next) = read_byte_timeout(Some(80)) else {
                    break;
                };
                if next == b'~' {
                    let code = String::from_utf8_lossy(&digits);
                    return match code.as_ref() {
                        "200" => Some(Escape::PasteStart),
                        "201" => Some(Escape::PasteEnd),
                        _ => None,
                    };
                }
                if !next.is_ascii_digit() {
                    return None;
                }
                digits.push(next);
            }
            None
        }
        _ => None,
    }
}

/// 处理 `ESC [ 2xx ~` 形式的括号粘贴标记（已读到 '2'）。
fn paste_kind() -> Option<Escape> {
    let mut digits = vec![b'2'];
    loop {
        let next = read_byte_timeout(Some(80))?;
        if next == b'~' {
            let code = String::from_utf8_lossy(&digits);
            return match code.as_ref() {
                "200" => Some(Escape::PasteStart),
                "201" => Some(Escape::PasteEnd),
                _ => None,
            };
        }
        if !next.is_ascii_digit() {
            return None;
        }
        digits.push(next);
    }
}

/// 从 stdin 读一个字节；timeout_ms 为 None 时阻塞等待。
#[cfg(unix)]
fn read_byte_timeout(timeout_ms: Option<u16>) -> Option<u8> {
    use std::os::fd::AsRawFd;
    let fd = io::stdin().as_raw_fd();
    if let Some(ms) = timeout_ms {
        let mut fds = [libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        }];
        // SAFETY: fds 是有效且长度正确的 pollfd 数组。
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), 1, i32::from(ms)) };
        if ready <= 0 || fds[0].revents & libc::POLLIN == 0 {
            return None;
        }
    }
    let mut byte = [0u8; 1];
    // SAFETY: byte 有 1 字节可写空间，fd 是标准输入。
    let n = unsafe { libc::read(fd, byte.as_mut_ptr().cast(), 1) };
    (n == 1).then_some(byte[0])
}

#[cfg(not(unix))]
fn read_byte_timeout(_timeout_ms: Option<u16>) -> Option<u8> {
    let mut byte = [0u8; 1];
    io::stdin().read(&mut byte).ok().filter(|n| *n == 1).map(|_| byte[0])
}

/// TTY 原始模式。Drop 时无条件恢复原始终端属性。
#[cfg(unix)]
struct RawMode {
    fd: i32,
    original: libc::termios,
}

#[cfg(unix)]
impl RawMode {
    fn enter() -> io::Result<Self> {
        use std::os::fd::AsRawFd;
        let fd = io::stdin().as_raw_fd();
        // SAFETY: fd 有效，termios 是栈上正确初始化的结构体。
        let mut original = unsafe { std::mem::zeroed::<libc::termios>() };
        if unsafe { libc::tcgetattr(fd, &mut original) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut raw = original;
        raw.c_iflag &= !(libc::BRKINT | libc::ICRNL | libc::INPCK | libc::ISTRIP | libc::IXON);
        raw.c_oflag &= !libc::OPOST;
        raw.c_cflag |= libc::CS8;
        raw.c_lflag &= !(libc::ECHO | libc::ICANON | libc::IEXTEN | libc::ISIG);
        raw.c_cc[libc::VMIN as usize] = 1;
        raw.c_cc[libc::VTIME as usize] = 0;
        // SAFETY: raw 是从 tcgetattr 读出的有效配置。
        if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { fd, original })
    }
}

#[cfg(unix)]
impl Drop for RawMode {
    fn drop(&mut self) {
        // SAFETY: original 来自本 fd 的 tcgetattr，恢复它总是安全的。
        unsafe {
            libc::tcsetattr(self.fd, libc::TCSANOW, &self.original);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn char_width_handles_cjk_and_combining() {
        assert_eq!(char_width('a'), 1);
        assert_eq!(char_width('中'), 2);
        assert_eq!(char_width('́'), 0);
        assert_eq!(display_width("a中b"), 4);
    }

    #[test]
    fn decode_pending_handles_split_utf8_and_invalid_bytes() {
        let mut pending = Vec::new();
        pending.extend_from_slice(&"中".as_bytes()[..2]);
        assert_eq!(decode_pending(&mut pending), None);
        pending.push("中".as_bytes()[2]);
        assert_eq!(decode_pending(&mut pending).as_deref(), Some("中"));

        pending.extend_from_slice(&[0xff, b'a']);
        assert_eq!(decode_pending(&mut pending), None);
        assert_eq!(decode_pending(&mut pending).as_deref(), Some("a"));
    }

    #[test]
    fn editing_insert_delete_and_word_start() {
        let mut buf = Vec::new();
        let mut cursor = 0;
        insert_str(&mut buf, &mut cursor, "你好 world");
        assert_eq!(buf.iter().collect::<String>(), "你好 world");
        assert_eq!(word_start(&buf, cursor), 3);
        let start = word_start(&buf, cursor);
        buf.drain(start..cursor);
        cursor = start;
        assert_eq!(buf.iter().collect::<String>(), "你好 ");
        // 退格：光标先左移再删除。
        cursor -= 1;
        buf.remove(cursor);
        assert_eq!(buf.iter().collect::<String>(), "你好");
        // Delete：删除光标右侧字符。
        insert_char(&mut buf, &mut cursor, 'a');
        cursor = 0;
        delete_at(&mut buf, &mut cursor);
        assert_eq!(buf.iter().collect::<String>(), "好a");
    }
}
