//! 模型仓库网页链接 → 结构化下载目标。
//!
//! 解析分层（兼顾「现在能用」与「未来新平台」）：
//! 1. 已知平台（HF / hf-mirror / ModelScope）走专用规则，能列举仓库文件、选变体；
//! 2. 未知平台走通用兜底：
//!    - 文件直链（末段是模型文件后缀）→ 直接下载，不依赖任何平台 API；
//!    - 仓库页（含 owner/repo[/tree|blob|resolve/...] 结构）→ 尽量提取文件直链；
//!    - 无法识别 → 给出可操作的提示（请粘贴文件直链）。
//! 纯字符串解析，不发网络请求；网络侧文件列举由 engine::catalog 负责。
//!
//! 未来接入新平台：在 PLATFORMS 表中加一条规则即可，通用兜底始终兜住未登记域名。

use serde::{Deserialize, Serialize};

use crate::error::{AppError, AppResult};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedModelUrl {
    pub source: String,
    pub repo: String,
    pub revision: String,
    /// blob / resolve / file-view 指向的具体文件；仓库或 tree 页面为 None。
    pub file: Option<String>,
    /// 未知平台的文件直链（完整 URL，含签名 query）。有值时下载直接用它，
    /// 不经过任何平台 API；已知平台为 None。
    pub direct_url: Option<String>,
    /// 用户粘贴的是 hf-mirror.com 链接：下载时优先走镜像而不是直连。
    #[serde(default)]
    pub prefer_mirror: bool,
}

/// 已知平台规则表。key 为 source，hosts 为可匹配域名（小写、不含端口）。
/// 新增平台只需在此登记，专用解析函数按 source 分派。
struct PlatformRule {
    source: &'static str,
    hosts: &'static [&'static str],
}

const PLATFORMS: &[PlatformRule] = &[
    PlatformRule {
        source: "hf",
        hosts: &["huggingface.co", "www.huggingface.co", "hf-mirror.com", "www.hf-mirror.com"],
    },
    PlatformRule {
        source: "modelscope",
        hosts: &["modelscope.cn", "www.modelscope.cn"],
    },
];

/// 常见模型权重后缀。命中即视为「文件直链」，可直接下载。
/// 这是通用兜底的核心：任何新平台只要提供文件直链，都能解析。
const MODEL_FILE_EXTENSIONS: &[&str] = &[
    ".gguf", ".safetensors", ".npz", ".bin", ".pt", ".pth", ".ckpt", ".onnx", ".mlx",
    ".ggml", ".model", ".safetensors.index.json",
];

fn decode_segment(value: &str) -> String {
    urlencoding::decode(value)
        .map(|cow| cow.into_owned())
        .unwrap_or_else(|_| value.to_string())
}

fn strip_query(input: &str) -> &str {
    input.split(['?', '#']).next().unwrap_or(input)
}

fn is_model_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    MODEL_FILE_EXTENSIONS.iter().any(|ext| lower.ends_with(ext))
}

fn match_platform(host: &str) -> Option<&'static str> {
    PLATFORMS
        .iter()
        .find(|rule| rule.hosts.iter().any(|h| *h == host))
        .map(|rule| rule.source)
}

/// 把用户粘贴的模型链接解析为 {source, repo, revision, file, directUrl}。
/// 允许省略协议（如 `hf-mirror.com/owner/name/tree/main`），自动补 https。
pub fn parse(input: &str) -> AppResult<ParsedModelUrl> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(AppError::Download("请输入模型链接".into()));
    }
    let raw = strip_query(trimmed);
    // direct_url 保留完整原始 URL（含 query），签名直链必须带参数。
    // 注意必须基于 trimmed（含 query）补 scheme：若基于已 strip_query 的 raw，
    // 省略协议的签名直链（cdn.x/model.gguf?token=xx）会丢掉鉴权参数导致 403。
    let direct_url = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    let full = if raw.contains("://") {
        raw.to_string()
    } else {
        format!("https://{raw}")
    };
    let (scheme, rest) = full
        .split_once("://")
        .ok_or_else(|| AppError::Download(format!("无法识别链接：{input}")))?;
    if scheme != "http" && scheme != "https" {
        return Err(AppError::Download(format!("不支持的链接协议：{scheme}")));
    }
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.to_ascii_lowercase();
    let segs: Vec<String> = path
        .split('/')
        .filter(|s| !s.is_empty())
        .map(decode_segment)
        .collect();

    let parsed = if let Some(source) = match_platform(&host) {
        match source {
            "hf" => parse_hf(&segs),
            "modelscope" => parse_modelscope(&segs),
            _ => parse_generic(&host, &segs, &direct_url),
        }
    } else {
        // 未知平台：通用兜底。
        parse_generic(&host, &segs, &direct_url)
    }?;
    Ok(with_host_hint(parsed, &host))
}

/// 粘贴 hf-mirror 链接时，用户已经明确表达了「走镜像」的意图；
/// 下载阶段据此优先镜像，避免在直连上干等超时。
fn with_host_hint(mut parsed: ParsedModelUrl, host: &str) -> ParsedModelUrl {
    if host == "hf-mirror.com" || host == "www.hf-mirror.com" {
        parsed.prefer_mirror = true;
    }
    parsed
}

fn base(source: &str, repo: String, revision: String, file: Option<String>, direct_url: Option<String>) -> ParsedModelUrl {
    ParsedModelUrl { source: source.into(), repo, revision, file, direct_url, prefer_mirror: false }
}

fn parse_hf(segs: &[String]) -> AppResult<ParsedModelUrl> {
    // 形如 owner/name[/tree|blob|resolve/main/path...]
    if segs.len() < 2 {
        return Err(AppError::Download("Hugging Face 链接缺少 owner/name".into()));
    }
    let repo = format!("{}/{}", segs[0], segs[1]);
    let action = segs.get(2).map(String::as_str);
    let (revision, file) = match action {
        None | Some("tree") => (
            segs.get(3).cloned().unwrap_or_else(|| "main".into()),
            None,
        ),
        Some("blob") | Some("resolve") => (
            segs.get(3).cloned().unwrap_or_else(|| "main".into()),
            join_file(&segs[4..]),
        ),
        Some(other) => {
            return Err(AppError::Download(format!(
                "无法识别 Hugging Face 链接路径：{other}"
            )));
        }
    };
    Ok(base("hf", repo, revision, file, None))
}

fn parse_modelscope(segs: &[String]) -> AppResult<ParsedModelUrl> {
    // 形如 models/owner/name[/file/view/master/path... | /tree/master/...]
    if segs.first().map(String::as_str) == Some("models") {
        if segs.len() < 3 {
            return Err(AppError::Download("ModelScope 链接缺少 owner/name".into()));
        }
        let repo = format!("{}/{}", segs[1], segs[2]);
        let action = segs.get(3).map(String::as_str);
        let (revision, file) = match action {
            None => ("master".into(), None),
            Some("file") if segs.get(4).map(String::as_str) == Some("view") => (
                segs.get(5).cloned().unwrap_or_else(|| "master".into()),
                join_file(&segs[6..]),
            ),
            Some("tree") | Some("blob") | Some("resolve") => (
                segs.get(4).cloned().unwrap_or_else(|| "master".into()),
                join_file(&segs[5..]),
            ),
            Some("file") => (
                segs.get(4).cloned().unwrap_or_else(|| "master".into()),
                join_file(&segs[5..]),
            ),
            Some(_) => ("master".into(), None),
        };
        return Ok(base("modelscope", repo, revision, file, None));
    }
    // 允许直接粘贴 owner/name（modelscope.cn/owner/name）
    if segs.len() >= 2 {
        return Ok(base("modelscope", format!("{}/{}", segs[0], segs[1]), "master".into(), None, None));
    }
    Err(AppError::Download("ModelScope 链接缺少 owner/name".into()))
}

/// 未知平台通用兜底。
/// 目标：只要能定位到一个模型文件（直链或含文件路径的仓库页），就允许下载。
fn parse_generic(host: &str, segs: &[String], direct_url: &str) -> AppResult<ParsedModelUrl> {
    let last = segs.last().map(String::as_str).unwrap_or("");

    // 1) 末段是模型文件后缀 → 文件直链，整个 URL 交给下载器。
    if is_model_file(last) {
        let repo = segs
            .get(segs.len().saturating_sub(2))
            .cloned()
            .unwrap_or_else(|| host.to_string());
        return Ok(base("direct", repo, "main".into(), Some(last.to_string()), Some(direct_url.to_string())));
    }

    // 2) 含 owner/repo[/blob|resolve|raw]/<revision>/<path> 结构 → 提取文件直链。
    //    兼容常见 Git 托管（GitHub/GitLab/Gitee 等）的文件页 URL。
    //    动作段后第一段通常是 revision（main/master/commit），需跳过再取文件路径。
    let action_idx = segs.iter().position(|s| matches!(s.as_str(), "blob" | "resolve" | "raw"));
    if let Some(idx) = action_idx {
        if idx >= 2 {
            let repo = format!("{}/{}", segs[idx - 2], segs[idx - 1]);
            let revision = segs.get(idx + 1).cloned().unwrap_or_else(|| "main".into());
            let file = join_file(&segs[idx + 2..]);
            // 即便末段不是已知后缀，只要 URL 里有显式文件动作，也当作直链尝试。
            if let Some(file) = file {
                return Ok(base("direct", repo, revision, Some(file), Some(direct_url.to_string())));
            }
        }
    }

    // 3) 纯 owner/repo 仓库页（未知平台无法列举文件 API）→ 明确提示，避免静默失败。
    if segs.len() >= 2 {
        return Err(AppError::Download(format!(
            "已识别 {host} 上的仓库 {}/{}，但该平台暂不支持自动列举文件；请粘贴具体模型文件直链（如 .gguf / .safetensors）后再解析。",
            segs[0], segs[1]
        )));
    }

    Err(AppError::Download(format!(
        "无法从该链接解析出模型文件：{host}。请粘贴模型文件直链（以 .gguf / .safetensors 等结尾）或 HF / ModelScope 仓库链接。"
    )))
}

fn join_file(parts: &[String]) -> Option<String> {
    let joined = parts.join("/");
    if joined.is_empty() {
        None
    } else {
        Some(joined)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hf_mlx_tree_url() {
        let p = parse("https://hf-mirror.com/prism-ml/Bonsai-27B-mlx-1bit/tree/main").unwrap();
        assert_eq!(p.source, "hf");
        assert_eq!(p.repo, "prism-ml/Bonsai-27B-mlx-1bit");
        assert_eq!(p.revision, "main");
        assert_eq!(p.file, None);
        assert_eq!(p.direct_url, None);
        assert!(p.prefer_mirror, "粘贴 hf-mirror 链接应自动优先镜像");
    }

    #[test]
    fn huggingface_direct_link_does_not_force_mirror() {
        let p = parse("https://huggingface.co/Qwen/Qwen3-VL-4B-Instruct-MLX-4bit/tree/main").unwrap();
        assert!(!p.prefer_mirror);
    }

    #[test]
    fn parses_modelscope_gguf_file_url() {
        let p = parse("https://www.modelscope.cn/models/vantagewithai/MiniMax-H3-comfyUI-GGUF/file/view/master/fl2va%2Fminimax_h3_fl2va-Q4_1.gguf").unwrap();
        assert_eq!(p.source, "modelscope");
        assert_eq!(p.repo, "vantagewithai/MiniMax-H3-comfyUI-GGUF");
        assert_eq!(p.revision, "master");
        assert_eq!(p.file.as_deref(), Some("fl2va/minimax_h3_fl2va-Q4_1.gguf"));
        assert_eq!(p.direct_url, None);
    }

    #[test]
    fn parses_hf_blob_url_without_scheme() {
        let p = parse("huggingface.co/Qwen/Qwen2.5-7B-Instruct-GGUF/blob/main/qwen2.5-7b-instruct-q4_k_m.gguf").unwrap();
        assert_eq!(p.source, "hf");
        assert_eq!(p.repo, "Qwen/Qwen2.5-7B-Instruct-GGUF");
        assert_eq!(p.file.as_deref(), Some("qwen2.5-7b-instruct-q4_k_m.gguf"));
    }

    #[test]
    fn parses_hf_resolve_with_nested_path() {
        let p = parse("https://huggingface.co/owner/repo/resolve/main/sub/dir/model.gguf?download=true").unwrap();
        assert_eq!(p.file.as_deref(), Some("sub/dir/model.gguf"));
    }

    #[test]
    fn parses_unknown_platform_model_file_direct_url() {
        let p = parse("https://cdn.newplatform.example.org/models/foo/Repo-7B-Q4_K_M.gguf?token=abc").unwrap();
        assert_eq!(p.source, "direct");
        assert_eq!(p.file.as_deref(), Some("Repo-7B-Q4_K_M.gguf"));
        assert_eq!(p.direct_url.as_deref(), Some("https://cdn.newplatform.example.org/models/foo/Repo-7B-Q4_K_M.gguf?token=abc"));
    }

    #[test]
    fn scheme_less_direct_url_keeps_signed_query() {
        // 省略协议的签名直链：query 里的 token 是鉴权参数，绝不能丢。
        let p = parse("cdn.newplatform.example.org/models/Repo-7B-Q4_K_M.gguf?token=abc&expires=9").unwrap();
        assert_eq!(p.source, "direct");
        assert_eq!(
            p.direct_url.as_deref(),
            Some("https://cdn.newplatform.example.org/models/Repo-7B-Q4_K_M.gguf?token=abc&expires=9")
        );
    }

    #[test]
    fn parses_unknown_platform_blob_style_url() {
        // 末段是 .gguf → 命中「文件直链」分支，整条 URL 作为直链下载。
        let p = parse("https://git.example.com/team/bigmodel/blob/main/weights/model-x.gguf").unwrap();
        assert_eq!(p.source, "direct");
        assert_eq!(p.file.as_deref(), Some("model-x.gguf"));
        assert!(p.direct_url.as_deref().unwrap().contains("git.example.com/team/bigmodel/blob/main/weights"));

        // 非模型后缀但含 resolve 动作 → 命中「仓库结构」分支，提取相对文件路径。
        let p2 = parse("https://git.example.com/team/bigmodel/resolve/main/weights/data.dat").unwrap();
        assert_eq!(p2.source, "direct");
        assert_eq!(p2.repo, "team/bigmodel");
        assert_eq!(p2.file.as_deref(), Some("weights/data.dat"));
    }

    #[test]
    fn unknown_platform_repo_page_gives_actionable_hint() {
        let err = parse("https://newplatform.example.com/owner/repo").unwrap_err();
        let msg = err.message();
        assert!(msg.contains("直链"), "提示应引导用户粘贴文件直链：{msg}");
    }

    #[test]
    fn rejects_non_model_direct_url() {
        // 既不是已知平台，末段也不是模型文件，且无 owner/repo：明确拒绝。
        assert!(parse("https://example.com/download").is_err());
    }
}
