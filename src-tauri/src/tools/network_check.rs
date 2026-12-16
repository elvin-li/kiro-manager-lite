use crate::net::{http_request, http_stream};
use crate::types::{IpInfo, SiteTestResult};
use crate::utils::now_ms;
use serde_json::Value;

const IP_TIMEOUT_MS: u64 = 6_000;
const SITE_TIMEOUT_MS: u64 = 10_000;

const BROWSER_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0 Safari/537.36";

fn site_url_for(id: &str) -> Option<&'static str> {
    match id {
        "github" => Some("https://github.com"),
        "google" => Some("https://www.google.com"),
        "youtube" => Some("https://www.youtube.com"),
        "kiro" => Some("https://kiro.dev"),
        "amazon" => Some("https://www.amazon.com"),
        _ => None,
    }
}

fn non_empty_str(val: Option<&Value>) -> Option<String> {
    val.and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn parse_ipinfo(d: &Value) -> Option<IpInfo> {
    let ip = non_empty_str(d.get("ip"))?;
    Some(IpInfo {
        ip,
        country: None,
        country_code: non_empty_str(d.get("country")),
        region: non_empty_str(d.get("region")),
        city: non_empty_str(d.get("city")),
        org: non_empty_str(d.get("org")),
        timezone: non_empty_str(d.get("timezone")),
        source: "ipinfo.io".to_string(),
    })
}

fn parse_ipapi(d: &Value) -> Option<IpInfo> {
    if d.get("error").and_then(|v| v.as_bool()).unwrap_or(false)
        || d.get("error").and_then(|v| v.as_str()).is_some()
    {
        return None;
    }
    let ip = non_empty_str(d.get("ip"))?;
    let asn = non_empty_str(d.get("asn"));
    let org = non_empty_str(d.get("org"));
    let combined_org = match (asn, org) {
        (Some(a), Some(o)) => Some(format!("{a} {o}")),
        (_, o) => o,
    };
    Some(IpInfo {
        ip,
        country: non_empty_str(d.get("country_name")),
        country_code: non_empty_str(d.get("country_code")),
        region: non_empty_str(d.get("region")),
        city: non_empty_str(d.get("city")),
        org: combined_org,
        timezone: non_empty_str(d.get("timezone")),
        source: "ipapi.co".to_string(),
    })
}

fn parse_ipsb(d: &Value) -> Option<IpInfo> {
    let ip = non_empty_str(d.get("ip"))?;
    let asn = d.get("asn").and_then(|v| v.as_u64()).map(|n| format!("AS{n}"));
    let org = non_empty_str(d.get("organization")).or_else(|| non_empty_str(d.get("isp")));
    let combined_org = match (asn, org) {
        (Some(a), Some(o)) => Some(format!("{a} {o}")),
        (_, o) => o,
    };
    Some(IpInfo {
        ip,
        country: non_empty_str(d.get("country")),
        country_code: non_empty_str(d.get("country_code")),
        region: non_empty_str(d.get("region")),
        city: non_empty_str(d.get("city")),
        org: combined_org,
        timezone: non_empty_str(d.get("timezone")),
        source: "ip.sb".to_string(),
    })
}

pub async fn get_ip_info() -> Result<IpInfo, String> {
    let providers: [(&str, &str, fn(&Value) -> Option<IpInfo>); 3] = [
        ("ipinfo.io", "https://ipinfo.io/json", parse_ipinfo),
        ("ipapi.co", "https://ipapi.co/json/", parse_ipapi),
        ("ip.sb", "https://api.ip.sb/geoip", parse_ipsb),
    ];

    let mut errors = Vec::new();
    let headers = [("Accept", "application/json"), ("User-Agent", "curl/8.0")];

    for (source, url, parser) in providers {
        match http_request(url, "GET", &headers, None, Some(IP_TIMEOUT_MS)).await {
            Ok(res) => {
                if !res.ok {
                    errors.push(format!("{source} HTTP {}", res.status));
                    continue;
                }
                match res.json::<Value>() {
                    Ok(val) => {
                        if let Some(info) = parser(&val) {
                            return Ok(info);
                        }
                        errors.push(format!("{source} 返回内容无法识别"));
                    }
                    Err(e) => errors.push(format!("{source} {e}")),
                }
            }
            Err(e) => errors.push(format!("{source} {e}")),
        }
    }

    Err(format!("查询 IP 失败：{}", errors.join("；")))
}

pub async fn test_site(id: &str) -> Result<SiteTestResult, String> {
    let url = site_url_for(id).ok_or_else(|| "未知的测试目标".to_string())?;
    let started = now_ms();
    let headers = [("User-Agent", BROWSER_UA), ("Accept", "text/html,*/*")];

    match http_stream(url, "GET", &headers, None, SITE_TIMEOUT_MS, None).await {
        Ok(res) => {
            let latency_ms = now_ms() - started;
            let status = res.status().as_u16();
            drop(res);
            Ok(SiteTestResult {
                id: id.to_string(),
                url: url.to_string(),
                ok: true,
                status: Some(status),
                latency_ms: Some(latency_ms),
                error: None,
            })
        }
        Err(message) => {
            let lower = message.to_lowercase();
            let err_text = if lower.contains("abort")
                || lower.contains("timed out")
                || lower.contains("timeout")
                || message.contains("超时")
            {
                format!("连接超时（{}s）", SITE_TIMEOUT_MS / 1000)
            } else {
                message
            };
            Ok(SiteTestResult {
                id: id.to_string(),
                url: url.to_string(),
                ok: false,
                status: None,
                latency_ms: Some(now_ms() - started),
                error: Some(err_text),
            })
        }
    }
}
