//! 在线模型目录：并行查询 Hugging Face / ModelScope 的公开搜索 API。
//!
//! 纯读取公开元数据，不下载权重、不需要凭证、不上传任何本机数据。
//! 查询失败时返回空列表由调用方处理，不影响已有内置目录。

use serde_json::Value;

use crate::constants::{
    HF_ENDPOINT, HF_MIRROR_ENDPOINT, ONLINE_CATALOG_LIMIT, ONLINE_CATALOG_TIMEOUT_SECS,
};
use crate::error::{AppError, AppResult};
use crate::types::OnlineModel;

/// ModelScope 站点 origin：用户在「运行时中心 / 发现页网络设置」里手填的地址优先
/// （支持私有镜像或反代站点），留空或非法时回退官方 www.modelscope.cn。
/// 接受三种写法：站点 origin、带 /models 的 web 根、完整 API 根——统一归一成站点 origin。
pub fn ms_site_base() -> String {
    let configured = crate::engine::registry::runtime_config()
        .read()
        .map(|cfg| cfg.modelscope_base.trim().trim_end_matches('/').to_string())
        .unwrap_or_default();
    if configured.is_empty() {
        return "https://www.modelscope.cn".into();
    }
    // 只接受 http/https，其余视为无效回退官方，避免拼出畸形 URL。
    if !configured.starts_with("http://") && !configured.starts_with("https://") {
        return "https://www.modelscope.cn".into();
    }
    let site = configured
        .trim_end_matches("/api/v1/models")
        .trim_end_matches("/models")
        .trim_end_matches('/');
    site.parse::<reqwest::Url>().map(|_| site.to_string()).unwrap_or_else(|_| "https://www.modelscope.cn".into())
}

/// ModelScope API 根（搜索 / 仓库文件列举）。
pub fn ms_api_root() -> String {
    format!("{}/api/v1/models", ms_site_base())
}

/// ModelScope 权重 resolve 根（下载直链与源页面）。
pub fn ms_web_root() -> String {
    format!("{}/models", ms_site_base())
}

/// 目录请求客户端：配置了代理时按代理重建（同地址缓存复用），否则原样返回。
pub fn http_with_proxy(default: &reqwest::Client) -> reqwest::Client {
    let proxy = crate::engine::registry::runtime_config()
        .read()
        .map(|cfg| cfg.catalog_proxy.trim().to_string())
        .unwrap_or_default();
    if proxy.is_empty() {
        return default.clone();
    }
    static CACHE: std::sync::Mutex<Option<(String, reqwest::Client)>> = std::sync::Mutex::new(None);
    if let Ok(guard) = CACHE.lock() {
        if let Some((cached, client)) = guard.as_ref() {
            if cached == &proxy {
                return client.clone();
            }
        }
    }
    let built = reqwest::Proxy::all(&proxy)
        .and_then(|proxy| {
            reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(15))
                .user_agent(crate::constants::USER_AGENT)
                .proxy(proxy)
                .build()
        })
        .map(|client| {
            if let Ok(mut guard) = CACHE.lock() {
                *guard = Some((proxy.clone(), client.clone()));
            }
            client
        });
    built.unwrap_or_else(|error| {
        log::warn!("目录代理 {proxy} 无效，回退直连：{error}");
        default.clone()
    })
}

/// HF API 的 repo id 必须保留 `/` 作为路径分隔符：
/// `urlencoding::encode("owner/name")` 会得到 `owner%2Fname`，
/// huggingface.co / hf-mirror.com 的 tree API 会直接返回 400
/// "repo name includes an url-encoded slash"。逐段编码才安全。
fn hf_repo_path(repo: &str) -> String {
    repo.trim()
        .trim_matches('/')
        .split('/')
        .map(|seg| urlencoding::encode(seg.trim()).into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

fn infer_params(text: &str) -> Option<f64> {
    // 匹配 0.5B / 1.5B / 7B / 14B / 70B 等参数量标记。
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'b' && i > 0 {
            let mut start = i;
            while start > 0 && (bytes[start - 1].is_ascii_digit() || bytes[start - 1] == b'.') {
                start -= 1;
            }
            if start < i {
                let token = &lower[start..i];
                if let Ok(n) = token.parse::<f64>() {
                    if (0.1..=1000.0).contains(&n) {
                        return Some(n);
                    }
                }
            }
        }
    }
    None
}

async fn fetch_json(http: &reqwest::Client, url: &str) -> AppResult<Value> {
    let resp = http
        .get(url)
        .header("Accept", "application/json")
        .timeout(std::time::Duration::from_secs(ONLINE_CATALOG_TIMEOUT_SECS))
        .send()
        .await?;
    if !resp.status().is_success() {
        return Err(AppError::Http(format!(
            "在线目录请求失败: HTTP {} ({url})",
            resp.status()
        )));
    }
    Ok(resp.json().await?)
}

/// 直连 / 镜像并发竞速：谁先返回有效 JSON 就用谁。
/// 旧逻辑是「直连超时后再试镜像」，国内网络下解析一个仓库最坏要等 24 秒，
/// 用户会以为「解析」按钮没反应。竞速后最坏只有一个请求的超时。
async fn fetch_json_any(http: &reqwest::Client, first: &str, second: &str) -> AppResult<Value> {
    if first == second {
        return fetch_json(http, first).await;
    }
    let mut first_future = Box::pin(fetch_json(http, first));
    let mut second_future = Box::pin(fetch_json(http, second));
    tokio::select! {
        biased;
        result = &mut first_future => match result {
            Ok(value) => Ok(value),
            Err(first_error) => second_future.await.or(Err(first_error)),
        },
        result = &mut second_future => match result {
            Ok(value) => Ok(value),
            Err(second_error) => first_future.await.or(Err(second_error)),
        },
    }
}

/// 查询 Hugging Face（自动镜像兜底，无递归）。page 从 1 起，透传给 HF 的 `p` 参数。
pub async fn search_hf(http: &reqwest::Client, query: &str, mirror: bool, page: u32) -> AppResult<Vec<OnlineModel>> {
    let q = urlencoding::encode(query.trim());
    let page = page.max(1);
    let direct_url = format!(
        "{HF_ENDPOINT}/api/models?search={q}&filter=gguf&sort=likes&direction=-1&limit={ONLINE_CATALOG_LIMIT}&p={page}&full=false"
    );
    let mirror_url = format!(
        "{HF_MIRROR_ENDPOINT}/api/models?search={q}&filter=gguf&sort=likes&direction=-1&limit={ONLINE_CATALOG_LIMIT}&p={page}&full=false"
    );
    // 直连与镜像竞速；mirror 参数只在两者同时可用时决定优先采用谁。
    let value = if mirror {
        fetch_json_any(http, &mirror_url, &direct_url).await?
    } else {
        fetch_json_any(http, &direct_url, &mirror_url).await?
    };
    let items = match value.as_array() {
        Some(arr) => arr,
        None => return Ok(Vec::new()),
    };
    let mut out = Vec::new();
    for item in items {
        let Some(id) = item.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        let tags: Vec<String> = item
            .get("tags")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|t| t.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        out.push(OnlineModel {
            id: format!("hf:{id}"),
            name: id.rsplit('/').next().unwrap_or(id).to_string(),
            repo: id.to_string(),
            source: "hf".into(),
            params_b: infer_params(id),
            likes: item.get("likes").and_then(|v| v.as_i64()),
            downloads: item.get("downloads").and_then(|v| v.as_i64()),
            updated_at: item
                .get("lastModified")
                .or_else(|| item.get("createdAt"))
                .and_then(|v| v.as_str())
                .map(str::to_string),
            tags,
            file: None,
        });
    }
    Ok(out)
}

/// 查询 ModelScope。page 从 1 起。
pub async fn search_modelscope(http: &reqwest::Client, query: &str, page: u32) -> AppResult<Vec<OnlineModel>> {
    let q = urlencoding::encode(query.trim());
    let page = page.max(1);
    let url = format!(
        "{}?Query={q}&PageSize={ONLINE_CATALOG_LIMIT}&PageNumber={page}&SortBy=Downloads&SortOrder=desc",
        ms_api_root()
    );
    let value = fetch_json(http, &url).await?;
    let items = value
        .get("Data")
        .and_then(|d| d.get("Models"))
        .and_then(|v| v.as_array())
        .or_else(|| value.get("models").and_then(|v| v.as_array()))
        .or_else(|| value.as_array());
    let Some(items) = items else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for item in items {
        let id = item
            .get("ModelId")
            .or_else(|| item.get("modelId"))
            .or_else(|| item.get("name"))
            .or_else(|| item.get("id"))
            .and_then(|v| v.as_str());
        let Some(id) = id else { continue };
        let path = item
            .get("Path")
            .or_else(|| item.get("path"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let repo = if path.is_empty() {
            id.to_string()
        } else {
            format!("{path}/{id}")
        };
        let tags: Vec<String> = item
            .get("Tags")
            .or_else(|| item.get("tags"))
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|t| t.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        out.push(OnlineModel {
            id: format!("ms:{repo}"),
            name: id.to_string(),
            repo,
            source: "modelscope".into(),
            params_b: infer_params(id),
            likes: item
                .get("Likes")
                .or_else(|| item.get("likes"))
                .and_then(|v| v.as_i64()),
            downloads: item
                .get("Downloads")
                .or_else(|| item.get("downloads"))
                .and_then(|v| v.as_i64()),
            updated_at: item
                .get("UpdatedAt")
                .or_else(|| item.get("updatedAt"))
                .and_then(|v| v.as_str())
                .map(str::to_string),
            tags,
            file: None,
        });
    }
    Ok(out)
}

/// 获取某个 HF 仓库中的 GGUF 文件列表（用于下载按钮预填文件名）。
/// 直连与镜像并发竞速，任一成功即可——国内网络下直连常不可达。
pub async fn hf_gguf_files(http: &reqwest::Client, repo: &str) -> AppResult<Vec<String>> {
    let repo_path = hf_repo_path(repo);
    let direct = format!("{HF_ENDPOINT}/api/models/{repo_path}/tree/main?recursive=true&expand=false");
    let mirror = format!("{HF_MIRROR_ENDPOINT}/api/models/{repo_path}/tree/main?recursive=true&expand=false");
    let value = fetch_json_any(http, &direct, &mirror).await?;
    let mut files = Vec::new();
    if let Some(items) = value.as_array() {
        for item in items {
            if item.get("type").and_then(|v| v.as_str()) != Some("file") {
                continue;
            }
            if let Some(path) = item.get("path").and_then(|v| v.as_str()) {
                if path.to_ascii_lowercase().ends_with(".gguf") {
                    files.push(path.to_string());
                }
            }
        }
    }
    Ok(files)
}

/// 获取 ModelScope 仓库中的 GGUF 文件列表。
pub async fn modelscope_gguf_files(http: &reqwest::Client, repo: &str) -> AppResult<Vec<String>> {
    let encoded = urlencoding::encode(repo);
    let url = format!(
        "{}/{encoded}/repo/files?Revision=master&Recursive=true",
        ms_api_root()
    );
    let value = fetch_json(http, &url).await?;
    let items = value
        .get("Data")
        .and_then(|d| d.get("Files"))
        .and_then(|v| v.as_array())
        .or_else(|| value.get("files").and_then(|v| v.as_array()));
    let mut files = Vec::new();
    if let Some(items) = items {
        for item in items {
            let path = item
                .get("Path")
                .or_else(|| item.get("path"))
                .and_then(|v| v.as_str());
            if let Some(path) = path {
                if path.to_ascii_lowercase().ends_with(".gguf") {
                    files.push(path.to_string());
                }
            }
        }
    }
    Ok(files)
}

/// 按来源获取仓库的 GGUF 文件列表。
pub async fn gguf_files(http: &reqwest::Client, repo: &str, source: &str) -> AppResult<Vec<String>> {
    let mut files = if source == "modelscope" {
        modelscope_gguf_files(http, repo).await?
    } else {
        hf_gguf_files(http, repo).await?
    };
    // 投影文件不能成为默认选择：mmproj*.gguf 常按字母序排在权重前面，
    // 一键下载会误下 projector 当作模型。把它排到最后供用户显式选择。
    files.sort_by_key(|path| crate::infra::scanner::is_mmproj_name(path));
    Ok(files)
}

/// 仓库文件条目：相对路径 + 可选体积（字节）。
#[derive(Debug, Clone)]
pub struct RepoFile {
    pub path: String,
    pub size_bytes: Option<u64>,
}

impl RepoFile {
    pub fn path_only(path: impl Into<String>) -> Self {
        Self { path: path.into(), size_bytes: None }
    }
}

/// 平台 API 的字节数可能是数字，也可能是字符串（ModelScope 的 Size）。
fn json_u64(value: Option<&Value>) -> Option<u64> {
    let value = value?;
    value
        .as_u64()
        .or_else(|| value.as_str()?.trim().parse::<u64>().ok())
}

/// 列出仓库全部文件（含体积），用于判定 GGUF / MLX bundle 并展示单文件占用。
/// 与 gguf_files 共用同一批 tree API，只是不过滤后缀；体积随同一次请求返回，
/// 不需要为每个文件再发 HEAD 请求。
pub async fn repo_files(
    http: &reqwest::Client,
    repo: &str,
    source: &str,
    revision: &str,
) -> AppResult<Vec<RepoFile>> {
    let rev = if revision.trim().is_empty() {
        if source == "modelscope" { "master" } else { "main" }
    } else {
        revision.trim()
    };
    if source == "modelscope" {
        let encoded = urlencoding::encode(repo);
        let url = format!(
            "{}/{encoded}/repo/files?Revision={}&Recursive=true",
            ms_api_root(),
            urlencoding::encode(rev)
        );
        let value = fetch_json(http, &url).await?;
        let items = value
            .get("Data")
            .and_then(|d| d.get("Files"))
            .and_then(|v| v.as_array())
            .or_else(|| value.get("files").and_then(|v| v.as_array()));
        let mut files = Vec::new();
        if let Some(items) = items {
            for item in items {
                // ModelScope 会把子目录也列进 Files（Type=tree），当成文件会出现在
                // 「文件明细」里并被误判用途，必须跳过。
                if item.get("Type").and_then(|v| v.as_str()) == Some("tree") {
                    continue;
                }
                if let Some(path) = item
                    .get("Path")
                    .or_else(|| item.get("path"))
                    .and_then(|v| v.as_str())
                {
                    files.push(RepoFile {
                        path: path.to_string(),
                        size_bytes: json_u64(item.get("Size").or_else(|| item.get("size"))),
                    });
                }
            }
        }
        return Ok(files);
    }

    let repo_path = hf_repo_path(repo);
    // expand=true 才会带上 lfs.size；否则 LFS 权重的 size 只是 pointer 体积，
    // 会把几 GB 的模型显示成 100 多字节。
    let direct = format!(
        "{HF_ENDPOINT}/api/models/{repo_path}/tree/{}?recursive=true&expand=true",
        urlencoding::encode(rev)
    );
    let mirror = format!(
        "{HF_MIRROR_ENDPOINT}/api/models/{repo_path}/tree/{}?recursive=true&expand=true",
        urlencoding::encode(rev)
    );
    let value = fetch_json_any(http, &direct, &mirror).await?;
    let mut files = Vec::new();
    if let Some(items) = value.as_array() {
        for item in items {
            if item.get("type").and_then(|v| v.as_str()) != Some("file") {
                continue;
            }
            if let Some(path) = item.get("path").and_then(|v| v.as_str()) {
                let size_bytes = json_u64(item.get("lfs").and_then(|l| l.get("size")))
                    .or_else(|| json_u64(item.get("size")));
                files.push(RepoFile { path: path.to_string(), size_bytes });
            }
        }
    }
    Ok(files)
}

/// 读取仓库根目录的 config.json（通常只有几 KB），用于下载前判定模型架构。
///
/// 与权重下载分离：失败时返回 `None`，调用方保持原有格式级判定，绝不阻断下载。
/// HF 仍走直连/镜像竞速，避免国内网络下直连超时拖慢「解析」按钮。
pub async fn fetch_model_config(
    http: &reqwest::Client,
    repo: &str,
    source: &str,
    revision: &str,
) -> Option<Value> {
    let rev = if revision.trim().is_empty() {
        if source == "modelscope" { "master" } else { "main" }
    } else {
        revision.trim()
    };
    let value = if source == "modelscope" {
        let encoded = urlencoding::encode(repo);
        let url = format!(
            "{}/{encoded}/resolve/{}/config.json",
            ms_web_root(),
            urlencoding::encode(rev)
        );
        fetch_json(http, &url).await.ok()
    } else {
        let repo_path = hf_repo_path(repo);
        let rev = urlencoding::encode(rev);
        let direct = format!("{HF_ENDPOINT}/{repo_path}/resolve/{rev}/config.json");
        let mirror = format!("{HF_MIRROR_ENDPOINT}/{repo_path}/resolve/{rev}/config.json");
        fetch_json_any(http, &direct, &mirror).await.ok()
    }?;
    // 少数仓库把 config.json 存成 LFS pointer（非 JSON），视为取不到。
    value.as_object()?;
    Some(value)
}

/// 统一搜索入口：按来源并行查询，单个来源失败不影响其它来源。
pub async fn search(
    http: &reqwest::Client,
    query: &str,
    source: &str,
    page: u32,
) -> AppResult<Vec<OnlineModel>> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let (hf_res, ms_res) = tokio::join!(
        async {
            if source == "hf" || source == "both" {
                search_hf(http, query, false, page).await
            } else {
                Ok(Vec::new())
            }
        },
        async {
            if source == "modelscope" || source == "both" {
                search_modelscope(http, query, page).await
            } else {
                Ok(Vec::new())
            }
        }
    );
    // 一次性消费两个结果：成功侧并入列表，失败侧留下方字符串用于错误提示。
    let mut out = Vec::new();
    let hf_error = match hf_res {
        Ok(mut v) => {
            out.append(&mut v);
            None
        }
        Err(error) => Some(error.to_string()),
    };
    let ms_error = match ms_res {
        Ok(mut v) => {
            out.append(&mut v);
            None
        }
        Err(error) => Some(error.to_string()),
    };
    // 已启用来源全部失败且无任何结果时返回明确错误，并带上各来源的失败原因，
    // 让用户能区分「网络不通」与「ModelScope 单独挂了」，并知道可以配代理。
    let hf_enabled = source == "hf" || source == "both";
    let ms_enabled = source == "modelscope" || source == "both";
    let all_failed = (!hf_enabled || hf_error.is_some()) && (!ms_enabled || ms_error.is_some());
    if out.is_empty() && all_failed {
        let mut reasons: Vec<String> = Vec::new();
        if hf_enabled {
            if let Some(reason) = hf_error {
                reasons.push(format!("Hugging Face：{reason}"));
            }
        }
        if ms_enabled {
            if let Some(reason) = ms_error {
                reasons.push(format!("ModelScope：{reason}"));
            }
        }
        return Err(AppError::Http(format!(
            "在线目录查询失败（{}）。可在搜索栏右侧「网络设置」填写代理地址或 ModelScope 站点地址后重试",
            reasons.join("；")
        )));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn infers_params_from_model_name() {
        assert_eq!(infer_params("Qwen2.5-7B-Instruct-GGUF"), Some(7.0));
        assert_eq!(infer_params("gemma-2-2b-it"), Some(2.0));
        assert_eq!(infer_params("no-params-here"), None);
    }

    #[test]
    fn hf_repo_path_keeps_slash_and_encodes_segments() {
        assert_eq!(
            hf_repo_path("prism-ml/Bonsai-27B-mlx-1bit"),
            "prism-ml/Bonsai-27B-mlx-1bit"
        );
        assert_eq!(
            hf_repo_path(" owner name /repo name "),
            "owner%20name/repo%20name"
        );
    }
}
