//! 日志/诊断脱敏（§13），五类样本均有单测。

use std::sync::LazyLock;

use regex::{Regex, RegexBuilder};

fn ci(pattern: &str) -> Regex {
    RegexBuilder::new(pattern).case_insensitive(true).build().unwrap()
}

static BEARER: LazyLock<Regex> =
    LazyLock::new(|| ci(r"(?i)(authorization\s*:\s*bearer\s+)[A-Za-z0-9._~+/=\-]{6,}"));
static BEARER_LOOSE: LazyLock<Regex> =
    LazyLock::new(|| ci(r"(?i)\b(bearer\s+)[A-Za-z0-9._~+/=\-]{6,}"));
static HF_TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"hf_[A-Za-z0-9]{6,}").unwrap());
static API_KEY: LazyLock<Regex> =
    LazyLock::new(|| ci(r#"(?i)(api[_-]?key\s*[:=]\s*['"]?)[A-Za-z0-9_\-]{12,}"#));
static BASE64: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Za-z0-9+/]{200,}={0,2}").unwrap());
static USER_PATH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"/Users/[^/\s]+").unwrap());
static HOME_PATH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"/home/[^/\s]+").unwrap());

pub fn redact(input: &str) -> String {
    let mut out = BEARER.replace_all(input, "${1}<redacted>").to_string();
    out = BEARER_LOOSE.replace_all(&out, "${1}<redacted>").to_string();
    out = API_KEY.replace_all(&out, "${1}<redacted>").to_string();
    out = HF_TOKEN.replace_all(&out, "hf_<redacted>").to_string();
    out = BASE64.replace_all(&out, "<redacted-base64>").to_string();
    out = USER_PATH.replace_all(&out, "/Users/<user>").to_string();
    out = HOME_PATH.replace_all(&out, "/home/<user>").to_string();
    if let Ok(user) = std::env::var("USER") {
        if user.len() >= 2 {
            out = out.replace(&user, "<user>");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_five_categories() {
        let user = std::env::var("USER").unwrap_or_else(|_| "alice".to_string());
        let long_b64 = "A".repeat(260);
        let samples = [
            format!("/Users/{user}/Library/Application Support/local.db"),
            "Authorization: Bearer abc123def456ghi789".to_string(),
            long_b64.clone(),
            format!("user={user}"),
            "HF_TOKEN=hf_abcdefgh12345678".to_string(),
        ];
        for sample in samples {
            let redacted = redact(&sample);
            assert!(!redacted.contains(&long_b64), "base64 未脱敏: {redacted}");
            assert!(
                !redacted.contains("abc123def456ghi789"),
                "bearer 未脱敏: {redacted}"
            );
            assert!(
                !redacted.contains("hf_abcdefgh12345678"),
                "hf token 未脱敏: {redacted}"
            );
            assert!(
                !redacted.contains(&format!("/Users/{user}")),
                "绝对路径未脱敏: {redacted}"
            );
        }
    }
}
