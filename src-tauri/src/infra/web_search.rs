//! 内置联网搜索：把搜索结果作为工具返回值交给模型，避免依赖外部搜索 API Key。
//!
//! 设计要点：
//! - 默认使用必应中国 RSS（`cn.bing.com/...&format=rss`），国内可直连且返回结构化 XML，
//!   不需要任何密钥；解析用 quick-xml（已在依赖树中，不引入新下载）。
//! - 同时支持 DuckDuckGo 与百度 HTML 作为可选来源；任一来源失败时自动回退到必应。
//! - 只做「取标题/链接/摘要」，不抓取正文页面：结果精简、延迟可控、不易被反爬。

use reqwest::Client;
use serde::{Deserialize, Serialize};

use crate::error::{AppError, AppResult};

/// 单条搜索结果。字段精简，直接喂给模型做引用来源。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

/// 支持的搜索来源。字符串值与设置界面/AppSettings.search_provider 一致。
pub const PROVIDER_BING: &str = "bing";
pub const PROVIDER_DUCKDUCKGO: &str = "duckduckgo";
pub const PROVIDER_BAIDU: &str = "baidu";
/// 兼容旧布局的必应中国入口。cn.bing.com 会把 `format=rss` 请求 302 到首页，
/// 因此只作为兜底，不作为首选。
const PROVIDER_BING_CN: &str = "bing-cn";

const SEARCH_TIMEOUT_SECS: u64 = 15;
const MAX_RESULTS: usize = 10;

/// 统一入口。按「用户选择的来源 → 必应 www → 必应 cn → DDG → 百度」依次尝试，
/// 任一来源返回非空结果即止。此前只在选择非必应来源时才回退，导致必应返回首页
/// HTML（被 302 重定向后没有 item）时直接报「没有返回结果」。
pub async fn search(
    http: &Client,
    provider: &str,
    query: &str,
    limit: usize,
) -> AppResult<Vec<SearchResult>> {
    let query = query.trim();
    if query.is_empty() {
        return Err(AppError::Config("搜索关键词为空".into()));
    }
    let limit = limit.clamp(1, MAX_RESULTS);
    let provider = provider.trim();
    let normalized = if provider.is_empty() {
        PROVIDER_BING
    } else {
        provider
    };

    // 首选用户配置的来源，其余按顺序兜底；去重且不去改用户选择。
    let mut attempts: Vec<&str> = vec![normalized];
    for fallback in [
        PROVIDER_BING,
        PROVIDER_BING_CN,
        PROVIDER_DUCKDUCKGO,
        PROVIDER_BAIDU,
    ] {
        if !attempts.contains(&fallback) {
            attempts.push(fallback);
        }
    }

    let mut last_error: Option<AppError> = None;
    let mut any_success = false;
    for candidate in attempts {
        match fetch_from(candidate, http, query, limit).await {
            Ok(results) if !results.is_empty() => return Ok(results),
            Ok(_) => {
                // 来源可用但确实没命中，仍可继续尝试其它来源。
                any_success = true;
                last_error = Some(AppError::Config("搜索未返回结果".into()));
            }
            Err(error) => last_error = Some(error),
        }
    }
    // 有来源成功响应但都为空 → 保持空结果（由上层给出换关键词提示）；
    // 全部请求失败 → 把真实网络错误交给上层，而不是笼统的「没有结果」。
    if any_success {
        Ok(Vec::new())
    } else {
        Err(last_error.unwrap_or_else(|| AppError::Http("搜索失败".into())))
    }
}

async fn fetch_from(
    provider: &str,
    http: &Client,
    query: &str,
    limit: usize,
) -> AppResult<Vec<SearchResult>> {
    match provider {
        PROVIDER_DUCKDUCKGO => search_duckduckgo(http, query, limit).await,
        PROVIDER_BAIDU => search_baidu(http, query, limit).await,
        PROVIDER_BING_CN => search_bing(http, query, limit, "cn.bing.com").await,
        _ => search_bing(http, query, limit, "www.bing.com").await,
    }
}

async fn fetch_text(http: &Client, url: &str) -> AppResult<String> {
    let resp = http
        .get(url)
        .header("Accept", "application/rss+xml, application/xml, text/xml, text/html, */*")
        .header("Accept-Language", "zh-CN,zh;q=0.9,en;q=0.8")
        .header("User-Agent", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/122.0 Safari/537.36")
        .timeout(std::time::Duration::from_secs(SEARCH_TIMEOUT_SECS))
        .send()
        .await
        .map_err(|e| AppError::Http(format!("搜索请求失败: {e}")))?;
    if !resp.status().is_success() {
        return Err(AppError::Http(format!("搜索请求返回 HTTP {}", resp.status())));
    }
    Ok(resp.text().await.map_err(|e| AppError::Http(format!("读取搜索结果失败: {e}")))?)
}

/// 必应 RSS：优先 `www.bing.com`（带 `mkt=zh-CN`），cn 入口仅作兜底。
/// `cn.bing.com/search?...&format=rss` 现会 302 到首页 HTML，解析后零 item，
/// 这是此前「搜索没有返回结果」的直接原因。
fn bing_rss_url(query: &str, limit: usize, host: &str) -> String {
    format!(
        "https://{host}/search?q={}&format=rss&mkt=zh-CN&count={}",
        urlencoding::encode(query),
        limit
    )
}

async fn search_bing(
    http: &Client,
    query: &str,
    limit: usize,
    host: &str,
) -> AppResult<Vec<SearchResult>> {
    let url = bing_rss_url(query, limit, host);
    let xml = fetch_text(http, &url).await?;
    ensure_rss(&xml)?;
    parse_bing_rss(&xml, limit)
}

/// 被重定向到首页时响应是 HTML，必须在解析前拦下，否则会被误判成「无搜索结果」。
fn ensure_rss(body: &str) -> AppResult<()> {
    let trimmed = body.trim_start().trim_start_matches('\u{feff}');
    if trimmed.starts_with("<?xml") || trimmed.starts_with("<rss") {
        Ok(())
    } else {
        Err(AppError::Http("搜索服务返回了网页而非 RSS 结果（可能被重定向）".into()))
    }
}

/// 解析必应 RSS。纯函数，便于用真实返回样本写单测。
fn parse_bing_rss(xml: &str, limit: usize) -> AppResult<Vec<SearchResult>> {
    use quick_xml::events::Event;
    use quick_xml::reader::Reader;

    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    let mut out: Vec<SearchResult> = Vec::new();
    let mut in_item = false;
    let mut field: Option<&str> = None;
    let (mut title, mut link, mut desc) = (String::new(), String::new(), String::new());

    loop {
        let event = match reader.read_event_into(&mut buf) {
            Ok(event) => event,
            Err(e) => return Err(AppError::Config(format!("搜索结果解析失败: {e}"))),
        };
        match event {
            Event::Start(e) => match e.name().as_ref() {
                "item" => {
                    in_item = true;
                    title.clear();
                    link.clear();
                    desc.clear();
                }
                "title" if in_item => field = Some("title"),
                "link" if in_item => field = Some("link"),
                "description" if in_item => field = Some("description"),
                _ => {}
            },
            Event::End(e) => {
                if e.name().as_ref() == "item" && in_item {
                    if !link.trim().is_empty() && !title.trim().is_empty() {
                        out.push(SearchResult {
                            title: clean_text(&title),
                            url: link.trim().to_string(),
                            snippet: clean_text(&desc),
                        });
                        if out.len() >= limit {
                            break;
                        }
                    }
                    in_item = false;
                }
                field = None;
            }
            Event::Text(e) => {
                if let Some(which) = field {
                    let raw = e.as_ref().to_string();
                    let text = decode_entities(&raw);
                    match which {
                        "title" => title.push_str(&text),
                        "link" => link.push_str(&text),
                        "description" => desc.push_str(&text),
                        _ => {}
                    }
                }
            }
            Event::CData(e) => {
                if let Some(which) = field {
                    let text = e.as_ref().to_string();
                    match which {
                        "title" => title.push_str(&text),
                        "link" => link.push_str(&text),
                        "description" => desc.push_str(&text),
                        _ => {}
                    }
                }
            }
            Event::GeneralRef(e) => {
                if let Some(which) = field {
                    let entity = format!("&{};", e.as_ref());
                    let text = decode_entities(&entity);
                    match which {
                        "title" => title.push_str(&text),
                        "link" => link.push_str(&text),
                        "description" => desc.push_str(&text),
                        _ => {}
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    Ok(out)
}

async fn search_duckduckgo(http: &Client, query: &str, limit: usize) -> AppResult<Vec<SearchResult>> {
    let html = fetch_text(
        http,
        &format!("https://html.duckduckgo.com/html/?q={}", urlencoding::encode(query)),
    )
    .await?;
    Ok(parse_duckduckgo_html(&html, limit))
}

fn parse_duckduckgo_html(html: &str, limit: usize) -> Vec<SearchResult> {
    let re = regex::Regex::new(
        r#"(?is)<a[^>]*class="[^"]*result__a[^"]*"[^>]*href="([^"]+)"[^>]*>(.*?)</a>"#,
    );
    let Ok(re) = re else { return Vec::new() };
    let mut out = Vec::new();
    for caps in re.captures_iter(html) {
        let url = resolve_ddg_url(&decode_entities(&caps[1]));
        let title = strip_tags(&caps[2]);
        // 摘要位于同一结果块后续约 4k 字符内的 result__snippet 节点。
        let tail = &html[caps.get(0).unwrap().end()..];
        let tail = &tail[..tail.len().min(4000)];
        let snippet = regex::Regex::new(r#"(?is)class="[^"]*result__snippet[^"]*"[^>]*>(.*?)</a>"#)
            .ok()
            .and_then(|r| r.captures(tail))
            .map(|c| strip_tags(&c[1]))
            .unwrap_or_default();
        if !url.is_empty() && !title.is_empty() {
            out.push(SearchResult { title, url, snippet });
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

async fn search_baidu(http: &Client, query: &str, limit: usize) -> AppResult<Vec<SearchResult>> {
    let html = fetch_text(
        http,
        &format!("https://www.baidu.com/s?wd={}", urlencoding::encode(query)),
    )
    .await?;
    Ok(parse_baidu_html(&html, limit))
}

fn parse_baidu_html(html: &str, limit: usize) -> Vec<SearchResult> {
    let re = regex::Regex::new(r#"(?is)<h3[^>]*>\s*<a[^>]*href="([^"]+)"[^>]*>(.*?)</a>"#);
    let Ok(re) = re else { return Vec::new() };
    let mut out = Vec::new();
    for caps in re.captures_iter(html) {
        let url = decode_entities(&caps[1]);
        let title = strip_tags(&caps[2]);
        let tail = &html[caps.get(0).unwrap().end()..];
        let tail = &tail[..tail.len().min(2500)];
        let snippet = regex::Regex::new(r#"(?is)<span[^>]*class="[^"]*(?:content-right|abstract|c-abstract)[^"]*"[^>]*>(.*?)</span>"#)
            .ok()
            .and_then(|r| r.captures(tail))
            .map(|c| strip_tags(&c[1]))
            .unwrap_or_else(|| strip_tags(tail).chars().take(240).collect());
        if !url.is_empty() && !title.is_empty() {
            out.push(SearchResult { title, url, snippet });
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

/// DuckDuckGo 的 href 形如 `//duckduckgo.com/l/?uddg=<encodeURIComponent(url)>&rut=...`。
fn resolve_ddg_url(raw: &str) -> String {
    let raw = raw.trim().trim_start_matches("//");
    if let Some(start) = raw.find("uddg=") {
        let value = &raw[start + 5..];
        let value = value.split('&').next().unwrap_or(value);
        let decoded = urlencoding::decode(value).unwrap_or_default().into_owned();
        return decoded;
    }
    if raw.starts_with("http://") || raw.starts_with("https://") {
        return raw.to_string();
    }
    String::new()
}

/// 去标签 + 折叠空白。搜索摘要里常残留 `<em>` 等内联标签。
fn strip_tags(input: &str) -> String {
    let re = regex::Regex::new(r"(?is)<script.*?</script>|<style.*?</style>|<[^>]+>");
    let plain = match re {
        Ok(re) => re.replace_all(input, " ").into_owned(),
        Err(_) => input.to_string(),
    };
    clean_text(&decode_entities(&plain))
}

fn clean_text(input: &str) -> String {
    input
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_string()
}

/// 解码 XML/HTML 常见实体。RSS 的 description 里常混有 `&nbsp;` 等非 XML 实体。
fn decode_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        rest = &rest[pos..];
        let Some(end_rel) = rest.find(';') else {
            out.push_str(rest);
            return out;
        };
        if end_rel > 32 {
            out.push('&');
            rest = &rest[1..];
            continue;
        }
        let entity = &rest[1..end_rel];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            "ndash" => Some('–'),
            "mdash" => Some('—'),
            "hellip" => Some('…'),
            "middot" => Some('·'),
            _ => {
                if let Some(hex) = entity.strip_prefix("#x").or_else(|| entity.strip_prefix("#X")) {
                    u32::from_str_radix(hex, 16)
                        .ok()
                        .and_then(char::from_u32)
                } else if let Some(dec) = entity.strip_prefix('#') {
                    dec.parse::<u32>().ok().and_then(char::from_u32)
                } else {
                    None
                }
            }
        };
        match decoded {
            Some(ch) => out.push(ch),
            None => {
                out.push('&');
                out.push_str(entity);
                out.push(';');
            }
        }
        rest = &rest[end_rel + 1..];
    }
    out.push_str(rest);
    out
}

/// 把搜索结果格式化为注入模型的上下文文本（带编号来源链接）。
pub fn results_to_context(results: &[SearchResult]) -> String {
    let mut context = String::from(
        "联网搜索结果（请优先依据以下内容回答；引用事实时标注对应的 [编号] 与链接，不要编造未出现的信息）：\n",
    );
    for (index, item) in results.iter().enumerate() {
        context.push_str(&format!(
            "\n[{}] {}\n链接: {}\n摘要: {}\n",
            index + 1,
            item.title,
            item.url,
            if item.snippet.is_empty() { "（无摘要）" } else { &item.snippet }
        ));
    }
    context.push_str("\n检索已完成。请基于以上内容直接回答用户的问题，不要再次调用 web_search。\n");
    context
}

/// 抓取页面时的硬上限：防止一个超长页面把整轮工具结果撑爆。
const FETCH_MAX_BYTES: u64 = 2 * 1024 * 1024;

/// 只允许公网 http(s) 页面。收紧到这一步是必要的：模型给出的 URL 不可信，
/// 若不拦截，工具就会变成探测 `127.0.0.1` 本机服务/云元数据的通道。
fn public_http_url(raw: &str) -> bool {
    let Some(rest) = raw
        .strip_prefix("https://")
        .or_else(|| raw.strip_prefix("http://"))
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    // userinfo（user@host）不能用来绕过主机名检查。
    let host_port = authority.rsplit('@').next().unwrap_or("");
    let host = if let Some(inner) = host_port.strip_prefix('[') {
        inner.split(']').next().unwrap_or("").to_ascii_lowercase()
    } else {
        host_port.split(':').next().unwrap_or("").to_ascii_lowercase()
    };
    if host.is_empty() {
        return false;
    }
    if host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
    {
        return false;
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        let blocked = match ip {
            std::net::IpAddr::V4(addr) => {
                addr.is_loopback()
                    || addr.is_private()
                    || addr.is_link_local()
                    || addr.is_unspecified()
                    || addr.is_multicast()
            }
            std::net::IpAddr::V6(addr) => {
                let first = addr.segments()[0];
                addr.is_loopback()
                    || addr.is_unspecified()
                    || addr.is_multicast()
                    // fc00::/7 唯一本地 + fe80::/10 链路本地。
                    || (first & 0xfe00) == 0xfc00
                    || (first & 0xffc0) == 0xfe80
            }
        };
        if blocked {
            return false;
        }
    }
    true
}

/// 把 HTML 转成模型可读的正文：先还原段落换行，再去脚本/样式/标签，
/// 最后按字符预算截断。返回（最终 URL, 正文）。
pub async fn fetch_page(url: &str, max_chars: usize) -> AppResult<(String, String)> {
    let url = url.trim();
    if !public_http_url(url) {
        return Err(AppError::Config(
            "只支持抓取公网 http/https 页面；内网地址、localhost 与非 http 协议已被拒绝".into(),
        ));
    }
    // 重定向策略是 Client 级别的，这里用独立客户端逐跳复用同一套白名单，
    // 不去改动主对话共享的 http 客户端（搜索/下载仍走原来的连接池）。
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if public_http_url(attempt.url().as_str()) {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .timeout(std::time::Duration::from_secs(SEARCH_TIMEOUT_SECS + 5))
        .build()
        .map_err(|e| AppError::Http(format!("抓取客户端初始化失败: {e}")))?;
    let mut resp = client
        .get(url)
        .header("Accept", "text/html,application/xhtml+xml,text/plain,*/*")
        .header("Accept-Language", "zh-CN,zh;q=0.9,en;q=0.8")
        .header("User-Agent", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/122.0 Safari/537.36")
        .send()
        .await
        .map_err(|e| AppError::Http(format!("抓取页面失败: {e}")))?;
    if !resp.status().is_success() {
        return Err(AppError::Http(format!(
            "抓取页面返回 HTTP {}",
            resp.status()
        )));
    }
    let final_url = resp.url().to_string();
    let mut body = Vec::new();
    let mut oversized = false;
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| AppError::Http(format!("读取页面失败: {e}")))?
    {
        if body.len() as u64 + chunk.len() as u64 > FETCH_MAX_BYTES {
            oversized = true;
            break;
        }
        body.extend_from_slice(&chunk);
    }
    let html = String::from_utf8_lossy(&body);
    let with_breaks = regex::Regex::new(r"(?i)</(p|div|li|h[1-6]|tr|section|article)>|<br\s*/?>")
        .map(|re| re.replace_all(&html, "\n").into_owned())
        .unwrap_or_else(|_| html.to_string());
    let plain = strip_tags(&with_breaks);
    let mut lines: Vec<String> = plain
        .lines()
        .map(str::trim)
        .filter(|line| line.len() >= 2)
        .map(str::to_string)
        .collect();
    lines.dedup();
    let mut text = lines.join("\n");
    let budget = max_chars.clamp(1000, 40_000);
    if text.chars().count() > budget {
        text = text.chars().take(budget).collect();
        text.push_str("\n…（页面正文已按长度截断）");
    }
    if oversized {
        text.push_str("\n…（页面体积超过 2MB，仅抓取了前部）");
    }
    Ok((final_url, text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fetch_url_rejects_internal_targets() {
        for url in [
            "http://localhost:8080/admin",
            "http://127.0.0.1:3000",
            "https://192.168.1.1/",
            "http://10.0.0.1/latest/meta-data",
            "http://169.254.169.254/",
            "file:///etc/passwd",
            "https://user@127.0.0.1/",
            "https://service.internal/",
        ] {
            assert!(!public_http_url(url), "{url} 不应被抓取");
        }
        for url in ["https://example.com/docs", "http://www.rust-lang.org/"] {
            assert!(public_http_url(url), "{url} 应被允许");
        }
    }

    #[test]
    fn rejects_html_redirect_instead_of_reporting_no_results() {
        let html = "<!doctype html><html><head><title>必应</title></head><body>首页</body></html>";
        assert!(ensure_rss(html).is_err());
        assert!(ensure_rss("<?xml version=\"1.0\"?><rss version=\"2.0\"><channel></channel></rss>").is_ok());
    }

    #[test]
    fn bing_rss_url_uses_www_and_zh_market() {
        let url = bing_rss_url("2026年5月23日 最新热点新闻", 5, "www.bing.com");
        assert!(url.starts_with("https://www.bing.com/search?"));
        assert!(url.contains("format=rss"));
        assert!(url.contains("mkt=zh-CN"));
        assert!(url.contains("count=5"));
        assert!(url.contains("%E6%9C%80%E6%96%B0%E7%83%AD%E7%82%B9%E6%96%B0%E9%97%BB"));
    }

    #[test]
    fn parses_bing_rss_with_entities() {
        let xml = r#"<?xml version="1.0"?><rss version="2.0"><channel><title>t</title>
        <item><title>测试 &amp; 结果</title><link>https://example.com/a?x=1&amp;y=2</link>
        <description>摘要 &lt;b&gt;加粗&lt;/b&gt; &nbsp;结束</description></item>
        <item><title>第二条</title><link>https://example.org/b</link><description><![CDATA[纯 <b>文本</b>]]></description></item>
        </channel></rss>"#;
        let results = parse_bing_rss(xml, 10).unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].title, "测试 & 结果");
        assert_eq!(results[0].url, "https://example.com/a?x=1&y=2");
        assert!(results[0].snippet.contains("<b>加粗</b>"));
        assert_eq!(results[1].snippet, "纯 <b>文本</b>");
    }

    #[test]
    fn parses_real_shape_bing_rss() {
        // 基于 cn.bing.com/...&format=rss 的真实返回结构（含版权段和多个 item）。
        let xml = r#"<?xml version="1.0" encoding="utf-8" ?><rss version="2.0"><channel>
        <title>必应：测试</title><link>http://www.bing.com</link><description>搜索结果</description>
        <copyright>版权所有 © 2026 Microsoft。</copyright>
        <item><title>标题一 - 站点</title><link>https://example.com/one</link><description>这是第一条摘要内容。</description></item>
        <item><title>标题二</title><link>https://example.com/two</link><description>第二条摘要。</description></item>
        </channel></rss>"#;
        let results = parse_bing_rss(xml, 5).unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].title, "标题一 - 站点");
        assert_eq!(results[1].url, "https://example.com/two");
        assert!(results_to_context(&results).contains("[2] 标题二"));
    }

    #[test]
    fn respects_limit_and_skips_empty_items() {
        let xml = "<rss><channel><item><title>no link</title></item>\
            <item><title>a</title><link>https://a.test</link><description>d</description></item>\
            <item><title>b</title><link>https://b.test</link><description>d</description></item></channel></rss>";
        let results = parse_bing_rss(xml, 1).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].url, "https://a.test");
    }

    #[test]
    fn decodes_numeric_entities() {
        assert_eq!(decode_entities("A&#x4E2D;&#25991;B"), "A中文B");
        assert_eq!(decode_entities("x &unknown; y"), "x &unknown; y");
    }

    #[test]
    fn resolves_ddg_redirect() {
        let raw = "//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fp%3Fa%3D1&rut=abc";
        assert_eq!(resolve_ddg_url(raw), "https://example.com/p?a=1");
    }

    #[test]
    fn context_has_numbered_sources() {
        let items = vec![SearchResult {
            title: "标题".into(),
            url: "https://example.com".into(),
            snippet: "摘要".into(),
        }];
        let context = results_to_context(&items);
        assert!(context.contains("[1] 标题"));
        assert!(context.contains("https://example.com"));
    }
}
