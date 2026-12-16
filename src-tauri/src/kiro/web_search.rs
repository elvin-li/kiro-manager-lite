use crate::kiro::chat::{api_key_headers, auth_headers};
use crate::kiro::endpoints::q_endpoint;
use crate::logging::log;
use crate::net::http_request;
use crate::utils::{local_date, now_ms, truncate_chars};
use rand::Rng;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebSearchResult {
    pub title: String,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_date: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WebSearchCredentials {
    pub access_token: String,
    pub profile_arn: Option<String>,
    pub region: Option<String>,
    pub api_key: bool,
}

fn mcp_request_id() -> String {
    const UPPER_LOWER: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    const LOWER: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut rng = rand::thread_rng();
    let part1: String = (0..22)
        .map(|_| UPPER_LOWER[rng.gen_range(0..UPPER_LOWER.len())] as char)
        .collect();
    let part2: String = (0..8)
        .map(|_| LOWER[rng.gen_range(0..LOWER.len())] as char)
        .collect();
    format!("web_search_tooluse_{part1}_{}_{part2}", now_ms())
}

#[derive(Deserialize)]
struct McpError {
    code: Option<i64>,
    message: Option<String>,
}

#[derive(Deserialize)]
struct McpContentItem {
    #[serde(rename = "type")]
    item_type: Option<String>,
    text: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct McpResult {
    content: Option<Vec<McpContentItem>>,
    is_error: Option<bool>,
}

#[derive(Deserialize)]
struct McpPayload {
    error: Option<McpError>,
    result: Option<McpResult>,
}

#[derive(Deserialize)]
struct SearchTextPayload {
    results: Option<Vec<WebSearchResult>>,
    error: Option<String>,
}

pub async fn kiro_web_search(
    query: &str,
    credentials: WebSearchCredentials,
) -> Result<Vec<WebSearchResult>, String> {
    let text = query.trim();
    if text.is_empty() {
        return Err("搜索词为空".to_string());
    }

    let endpoint = format!("{}/mcp", q_endpoint(credentials.region.as_deref()));
    let mut headers = if credentials.api_key {
        api_key_headers(&credentials.access_token)
    } else {
        auth_headers(&credentials.access_token)
    };
    headers.push(("Accept".to_string(), "*/*".to_string()));
    headers.push(("Amz-Sdk-Request".to_string(), "attempt=1; max=3".to_string()));
    headers.push(("Amz-Sdk-Invocation-Id".to_string(), Uuid::new_v4().to_string()));
    if !credentials.api_key {
        if let Some(arn) = credentials.profile_arn.as_deref().filter(|s| !s.is_empty()) {
            headers.push(("x-amzn-kiro-profile-arn".to_string(), arn.to_string()));
        }
    }

    let hdr_refs: Vec<(&str, &str)> = headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();

    let body = serde_json::json!({
        "id": mcp_request_id(),
        "jsonrpc": "2.0",
        "method": "tools/call",
        "params": {
            "name": "web_search",
            "arguments": { "query": text }
        }
    });
    let body_bytes = serde_json::to_vec(&body).map_err(|e| e.to_string())?;

    let res = http_request(&endpoint, "POST", &hdr_refs, Some(body_bytes), Some(30_000)).await?;
    let raw = res.text();
    if !res.ok {
        let snippet = truncate_chars(&raw, 300);
        return Err(format!(
            "MCP HTTP {}: {}",
            res.status,
            if snippet.is_empty() {
                "没有响应体".to_string()
            } else {
                snippet
            }
        ));
    }

    let payload: McpPayload = serde_json::from_str(&raw)
        .map_err(|_| format!("MCP 返回的不是 JSON：{}", truncate_chars(&raw, 200)))?;

    if let Some(err) = payload.error {
        return Err(format!(
            "MCP error {}: {}",
            err.code.unwrap_or(-1),
            err.message.unwrap_or_else(|| "未知错误".to_string())
        ));
    }
    if payload
        .result
        .as_ref()
        .and_then(|r| r.is_error)
        .unwrap_or(false)
    {
        return Err("MCP 返回 web_search 执行失败".to_string());
    }

    let first_text = payload
        .result
        .and_then(|r| r.content)
        .and_then(|c| c.into_iter().next())
        .filter(|item| item.item_type.as_deref() == Some("text"))
        .and_then(|item| item.text)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "MCP 返回内容为空".to_string())?;

    let parsed: SearchTextPayload = serde_json::from_str(&first_text).map_err(|_| {
        format!(
            "MCP 返回的搜索结果不是合法 JSON：{}",
            truncate_chars(&first_text, 200)
        )
    })?;
    if let Some(err_msg) = parsed.error.as_deref().filter(|s| !s.trim().is_empty()) {
        return Err(format!("搜索失败：{err_msg}"));
    }

    let results = parsed.results.unwrap_or_default();
    log(
        "debug",
        &format!("[WebSearch] \"{text}\" → {} 条结果", results.len()),
    );
    Ok(results)
}

pub fn format_search_results(query: &str, results: &[WebSearchResult]) -> String {
    let today = local_date();
    if results.is_empty() {
        return format!("No results found for \"{query}\" (searched on {today}).");
    }
    let lines: Vec<String> = results
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let snippet = r.snippet.as_deref().unwrap_or("").trim();
            let clipped = if snippet.chars().count() > 300 {
                format!("{}…", truncate_chars(snippet, 300))
            } else {
                snippet.to_string()
            };
            let date = r
                .published_date
                .and_then(chrono::DateTime::from_timestamp_millis)
                .map(|dt| format!(" ({})", dt.format("%Y-%m-%d")))
                .unwrap_or_default();
            let mut parts = vec![format!("{}. {}{}", i + 1, r.title, date)];
            if !clipped.is_empty() {
                parts.push(format!("   {clipped}"));
            }
            parts.push(format!("   {}", r.url));
            parts.join("\n")
        })
        .collect();

    format!(
        "Search results for \"{query}\" (searched on {today}; if these look outdated for a question about recent events, search again with the current year):\n\n{}",
        lines.join("\n\n")
    )
}
