use crate::logging::log;
use crate::types::{ModelEffort, FALLBACK_MODEL_IDS};
use crate::utils::{local_date, now_ms, truncate_chars};
use bytes::Bytes;
use regex::{Captures, Regex};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use tokio::sync::mpsc;
use uuid::Uuid;

// ============ 模型映射与推理档位 (from shared/proxyModels.ts) ============

const ALIASES: &[(&str, &str)] = &[
    // Claude Code 常用的官方带日期名
    ("claude-sonnet-4-5-20250929", "claude-sonnet-4.5"),
    ("claude-haiku-4-5-20251001", "claude-haiku-4.5"),
    ("claude-opus-4-5-20251101", "claude-opus-4.5"),
    ("claude-sonnet-4-20250514", "claude-sonnet-4"),
    // 老一代名字
    ("claude-3-5-sonnet", "claude-sonnet-4.5"),
    ("claude-3-5-sonnet-latest", "claude-sonnet-4.5"),
    ("claude-3-opus", "claude-opus-4.5"),
    ("claude-3-sonnet", "claude-sonnet-4"),
    ("claude-3-haiku", "claude-haiku-4.5"),
    ("claude-sonnet-latest", "claude-sonnet-4.5"),
    ("claude-opus-latest", "claude-opus-4.5"),
    // Codex / OpenAI 系
    ("gpt-4", "claude-sonnet-4.5"),
    ("gpt-4o", "claude-sonnet-4.5"),
    ("gpt-4o-mini", "claude-haiku-4.5"),
    ("gpt-4-turbo", "claude-sonnet-4.5"),
    ("gpt-4.1", "claude-sonnet-4.5"),
    ("gpt-5", "claude-sonnet-4.5"),
    ("gpt-5-codex", "claude-sonnet-4.5"),
    ("gpt-5-mini", "claude-haiku-4.5"),
    ("gpt-3.5-turbo", "claude-haiku-4.5"),
    ("o3", "claude-opus-4.5"),
    ("o4-mini", "claude-haiku-4.5"),
];

const THINKING_SUFFIX: &str = "-thinking";
const CURSOR_PREFIX: &str = "kiro-";

#[derive(Debug, Clone)]
pub struct MappedModel {
    pub model_id: String,
    pub thinking: bool,
    pub fallback: bool,
}

pub fn map_proxy_model(
    raw: &str,
    fallback_model: &str,
    known_ids: Option<&[String]>,
) -> MappedModel {
    static DOTTED_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(claude-[a-z]+)-(\d+)-(\d{1,2})($|[^\d].*)$").unwrap());
    static DATE_SUFFIX_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"-\d{8}$").unwrap());
    static CLAUDE_PREFIX_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^claude-(opus|sonnet|haiku)-\d+(\.\d{1,2})?(-\d{8})?$").unwrap()
    });

    let trimmed = raw.trim();
    let input = if trimmed.len() >= 4
        && trimmed.is_char_boundary(trimmed.len() - 4)
        && trimmed[trimmed.len() - 4..].eq_ignore_ascii_case("[1m]")
    {
        &trimmed[..trimmed.len() - 4]
    } else {
        trimmed
    };
    let lower = input.to_lowercase();
    let thinking = lower.ends_with(THINKING_SUFFIX);
    let base = if thinking {
        &lower[..lower.len() - THINKING_SUFFIX.len()]
    } else {
        lower.as_str()
    };

    let stripped = base.strip_prefix(CURSOR_PREFIX).unwrap_or(base);
    if stripped.is_empty() {
        return MappedModel {
            model_id: fallback_model.to_string(),
            thinking,
            fallback: true,
        };
    }
    if stripped == "auto" || stripped == "default" {
        return MappedModel {
            model_id: "auto".to_string(),
            thinking,
            fallback: false,
        };
    }

    let mut known: HashMap<String, String> = HashMap::new();
    match known_ids {
        Some(ids) => {
            for id in ids {
                known.insert(id.to_lowercase(), id.clone());
            }
        }
        None => {
            for &id in FALLBACK_MODEL_IDS {
                known.insert(id.to_lowercase(), id.to_string());
            }
        }
    }

    if let Some(exact) = known.get(stripped) {
        return MappedModel {
            model_id: exact.clone(),
            thinking,
            fallback: false,
        };
    }

    if base.starts_with(CURSOR_PREFIX) {
        if let Some(claude_hit) = known.get(&format!("claude-{stripped}")) {
            return MappedModel {
                model_id: claude_hit.clone(),
                thinking,
                fallback: false,
            };
        }
    }

    let dotted = DOTTED_RE
        .replace(stripped, |caps: &Captures| {
            format!("{}-{}.{}{}", &caps[1], &caps[2], &caps[3], &caps[4])
        })
        .into_owned();
    if let Some(dotted_hit) = known.get(&dotted) {
        return MappedModel {
            model_id: dotted_hit.clone(),
            thinking,
            fallback: false,
        };
    }

    let undated = DATE_SUFFIX_RE.replace(&dotted, "").into_owned();
    if let Some(undated_hit) = known.get(&undated) {
        return MappedModel {
            model_id: undated_hit.clone(),
            thinking,
            fallback: false,
        };
    }

    if let Some(&(_, alias)) = ALIASES.iter().find(|&&(k, _)| k == stripped) {
        let resolved = known
            .get(alias)
            .cloned()
            .unwrap_or_else(|| alias.to_string());
        return MappedModel {
            model_id: resolved,
            thinking,
            fallback: false,
        };
    }

    if CLAUDE_PREFIX_RE.is_match(&dotted) {
        return MappedModel {
            model_id: dotted,
            thinking,
            fallback: false,
        };
    }

    MappedModel {
        model_id: fallback_model.to_string(),
        thinking,
        fallback: true,
    }
}

const EFFORT_ORDER: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh", "max"];

fn effort_from_budget(budget: u64) -> &'static str {
    if budget <= 4_000 {
        "low"
    } else if budget <= 16_000 {
        "medium"
    } else if budget <= 32_000 {
        "high"
    } else if budget <= 64_000 {
        "xhigh"
    } else {
        "max"
    }
}

fn nearest_effort(wanted: &str, options: &[String]) -> Option<String> {
    if options.is_empty() {
        return None;
    }
    if options.iter().any(|o| o == wanted) {
        return Some(wanted.to_string());
    }
    let rank = EFFORT_ORDER.iter().position(|&e| e == wanted)?;
    let mut ranked: Vec<(&str, usize)> = options
        .iter()
        .filter_map(|option| {
            EFFORT_ORDER
                .iter()
                .position(|&e| e == option.as_str())
                .map(|r| (option.as_str(), r))
        })
        .collect();
    if ranked.is_empty() {
        return None;
    }
    ranked.sort_by_key(|&(_, r)| r);
    let lower: Vec<&str> = ranked
        .iter()
        .filter(|&&(_, r)| r <= rank)
        .map(|&(opt, _)| opt)
        .collect();
    if let Some(&last) = lower.last() {
        Some(last.to_string())
    } else {
        Some(ranked[0].0.to_string())
    }
}

pub struct EffortInput<'a> {
    pub model_id: &'a str,
    pub schema: Option<&'a ModelEffort>,
    pub requested: Option<&'a str>,
    pub budget: Option<u64>,
    pub configured: Option<&'a str>,
    pub is_default_model: bool,
}

pub fn resolve_effort(input: EffortInput<'_>) -> Option<String> {
    let options = input.schema.map(|s| s.options.as_slice()).unwrap_or(&[]);
    if options.is_empty() {
        return None;
    }
    let _ = input.model_id;
    let wanted = input
        .requested
        .filter(|s| !s.is_empty())
        .or_else(|| input.budget.map(effort_from_budget))
        .or_else(|| {
            if input.is_default_model {
                input.configured.filter(|s| !s.is_empty())
            } else {
                None
            }
        })?;
    nearest_effort(&wanted.to_lowercase(), options)
}

pub fn estimate_tokens(text: &str) -> u64 {
    if text.is_empty() {
        return 0;
    }
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut cjk = 0u64;
    let mut rest = 0u64;
    let mut i = 0usize;
    while i < units.len() {
        let c = units[i];
        if (0x3000..=0x9fff).contains(&c)
            || (0xac00..=0xd7af).contains(&c)
            || (0xff00..=0xffef).contains(&c)
        {
            cjk += 1;
            i += 1;
            continue;
        }
        rest += 1;
        if (0xd800..=0xdbff).contains(&c)
            && i + 1 < units.len()
            && (0xdc00..=0xdfff).contains(&units[i + 1])
        {
            i += 2;
        } else {
            i += 1;
        }
    }
    ((cjk as f64) * 1.5 + (rest as f64) / 4.0).ceil() as u64
}

// ============ 中立消息结构 ============

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KiroImageSource {
    pub bytes: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KiroImage {
    pub format: String,
    pub source: KiroImageSource,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NormToolUse {
    pub tool_use_id: String,
    pub name: String,
    pub input: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NormToolResultContent {
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NormToolResult {
    pub tool_use_id: String,
    pub content: Vec<NormToolResultContent>,
    pub status: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct NormMessage {
    pub role: String, // "user" | "assistant"
    pub text: String,
    pub images: Vec<KiroImage>,
    pub tool_uses: Vec<NormToolUse>,
    pub tool_results: Vec<NormToolResult>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NormTool {
    pub name: String,
    pub description: String,
    pub schema: Map<String, Value>,
    pub managed: bool,
}

pub const WEB_SEARCH_TOOL: &str = "web_search";
pub const MAX_WEB_SEARCH_ROUNDS: usize = 5;

pub fn web_search_tool_spec() -> NormTool {
    let mut query_prop = Map::new();
    query_prop.insert("type".to_string(), json!("string"));
    query_prop.insert(
        "description".to_string(),
        json!("The search query, in the language most likely to match sources."),
    );
    let mut properties = Map::new();
    properties.insert("query".to_string(), Value::Object(query_prop));

    let mut schema = Map::new();
    schema.insert("type".to_string(), json!("object"));
    schema.insert("properties".to_string(), Value::Object(properties));
    schema.insert("required".to_string(), json!(["query"]));
    schema.insert("additionalProperties".to_string(), json!(false));

    NormTool {
        name: WEB_SEARCH_TOOL.to_string(),
        managed: true,
        description: format!(
            "Search the public web for current information. Today's date is {}; \
            your training data is older than that, so never assume the current year from it. \
            Use this whenever the answer depends on recent events, prices, versions, or anything that \
            may have changed after your training data, or when the user explicitly asks you to search. \
            For recent news or \"latest\" questions, use the current year (or no year at all) in the query, \
            and prefer the newest sources in the results. Do not use it for questions about yourself \
            (your name, model or capabilities), for general knowledge you already have, or for the \
            user's own code and files. Returns a ranked list of titles, URLs and snippets.",
            local_date()
        ),
        schema,
    }
}

#[derive(Debug, Clone)]
pub struct ToolOrigin {
    pub name: String,
    pub namespace: Option<String>,
    pub custom: bool,
}

#[derive(Debug, Clone)]
pub struct NormalizedRequest {
    pub model: String,
    pub stream: bool,
    pub system: String,
    pub messages: Vec<NormMessage>,
    pub tools: Vec<NormTool>,
    pub max_tokens: Option<u64>,
    pub thinking: bool,
    pub effort: Option<String>,
    pub thinking_budget: Option<u64>,
    pub web_search_max_uses: Option<usize>,
    pub tools_disabled: bool,
    pub server_search_query: Option<String>,
    pub server_search: bool,
    pub tool_origins: Option<HashMap<String, ToolOrigin>>,
    pub session_hint: Option<String>,
}

const EMPTY_TEXT: &str = ".";
const EMPTY_ASSISTANT_TEXT: &str = "";
const IMAGE_ONLY_TEXT: &str = "Please analyze the attached image.";
const TOOL_IMAGE_PLACEHOLDER: &str = "[Tool returned an image, see attachment]";
const CANCELLED_TOOL_RESULT: &str = "Tool call was cancelled before it returned a result.";
const PRIMING_REPLY: &str = "I will follow these instructions.";
const TOOL_NAME_LIMIT: usize = 64;
const TOOL_USE_ID_LIMIT: usize = 64;
const TOOL_DESC_LIMIT: usize = 10_000;
const DEFAULT_PAYLOAD_BYTES: usize = 153_600 * 1024;
const HISTORY_TRUNCATE_CHARS: usize = 4_000;
const TRUNCATED_NOTE: &str =
    "[Earlier conversation history was truncated to fit the model's input limit. Older messages and tool activity have been omitted.]";

fn as_record(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(|v| v.as_object())
}

fn str_val(value: Option<&Value>) -> String {
    value
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

fn empty_message(role: &str) -> NormMessage {
    NormMessage {
        role: role.to_string(),
        text: String::new(),
        images: Vec::new(),
        tool_uses: Vec::new(),
        tool_results: Vec::new(),
    }
}

fn normalize_image_format(raw: &str) -> String {
    let format = raw.to_lowercase();
    if format == "jpg" {
        "jpeg".to_string()
    } else {
        format
    }
}

fn image_from_data_url(url: &str) -> Option<KiroImage> {
    static DATA_URL_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^data:image/([a-z0-9.+-]+);base64,(.+)$").unwrap());
    let caps = DATA_URL_RE.captures(url.trim())?;
    Some(KiroImage {
        format: normalize_image_format(&caps[1]),
        source: KiroImageSource {
            bytes: caps[2].to_string(),
        },
    })
}

// ============ Anthropic → 中立结构 ============

fn anthropic_system(value: Option<&Value>) -> String {
    let Some(v) = value else {
        return String::new();
    };
    if let Some(s) = v.as_str() {
        return s.to_string();
    }
    let Some(arr) = v.as_array() else {
        return String::new();
    };
    arr.iter()
        .filter_map(|block| as_record(Some(block)).and_then(|b| b.get("text")).and_then(|t| t.as_str()))
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn anthropic_image(block: &Map<String, Value>) -> Option<KiroImage> {
    let source = as_record(block.get("source"))?;
    let data = str_val(source.get("data"));
    if data.is_empty() {
        return None;
    }
    let media_type = {
        let mt = str_val(source.get("media_type"));
        if mt.is_empty() {
            "image/png".to_string()
        } else {
            mt
        }
    };
    let fmt = media_type.strip_prefix("image/").unwrap_or(&media_type);
    Some(KiroImage {
        format: normalize_image_format(fmt),
        source: KiroImageSource { bytes: data },
    })
}

fn tool_result_text(content: Option<&Value>) -> (String, Vec<KiroImage>) {
    let Some(c) = content else {
        return (String::new(), Vec::new());
    };
    if let Some(s) = c.as_str() {
        return (s.to_string(), Vec::new());
    }
    let Some(arr) = c.as_array() else {
        if c.is_null() {
            return (String::new(), Vec::new());
        }
        return (serde_json::to_string(c).unwrap_or_default(), Vec::new());
    };
    let mut texts = Vec::new();
    let mut images = Vec::new();
    for raw in arr {
        let Some(block) = as_record(Some(raw)) else {
            continue;
        };
        match block.get("type").and_then(|v| v.as_str()) {
            Some("text") => {
                let t = str_val(block.get("text"));
                if !t.is_empty() {
                    texts.push(t);
                }
            }
            Some("image") => {
                if let Some(img) = anthropic_image(block) {
                    images.push(img);
                }
            }
            _ => {}
        }
    }
    (texts.join("\n"), images)
}

pub fn normalize_anthropic_request(body: &Map<String, Value>) -> NormalizedRequest {
    let mut messages = Vec::new();

    if let Some(arr) = body.get("messages").and_then(|v| v.as_array()) {
        for raw in arr {
            let Some(item) = as_record(Some(raw)) else {
                continue;
            };
            let role = if item.get("role").and_then(|v| v.as_str()) == Some("assistant") {
                "assistant"
            } else {
                "user"
            };
            let mut message = empty_message(role);
            let mut texts = Vec::new();

            if let Some(s) = item.get("content").and_then(|v| v.as_str()) {
                if !s.is_empty() {
                    texts.push(s.to_string());
                }
            } else if let Some(blocks) = item.get("content").and_then(|v| v.as_array()) {
                for raw_block in blocks {
                    let Some(block) = as_record(Some(raw_block)) else {
                        continue;
                    };
                    match block.get("type").and_then(|v| v.as_str()) {
                        Some("text") => {
                            let t = str_val(block.get("text"));
                            if !t.is_empty() {
                                texts.push(t);
                            }
                        }
                        Some("thinking") | Some("redacted_thinking") => {}
                        Some("image") => {
                            if let Some(img) = anthropic_image(block) {
                                message.images.push(img);
                            }
                        }
                        Some("tool_use") => {
                            message.tool_uses.push(NormToolUse {
                                tool_use_id: str_val(block.get("id")),
                                name: str_val(block.get("name")),
                                input: as_record(block.get("input")).cloned().unwrap_or_default(),
                            });
                        }
                        Some("server_tool_use") => {
                            let query = as_record(block.get("input"))
                                .and_then(|inp| inp.get("query"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            if !query.is_empty() {
                                texts.push(format!("[web_search] {query}"));
                            }
                        }
                        Some("web_search_tool_result") => {
                            if let Some(hits) = block.get("content").and_then(|v| v.as_array()) {
                                let lines: Vec<String> = hits
                                    .iter()
                                    .filter_map(|h| as_record(Some(h)))
                                    .filter(|h| {
                                        h.get("type").and_then(|v| v.as_str())
                                            == Some("web_search_result")
                                    })
                                    .map(|h| {
                                        format!(
                                            "- {} {}",
                                            str_val(h.get("title")),
                                            str_val(h.get("url"))
                                        )
                                    })
                                    .collect();
                                if !lines.is_empty() {
                                    texts.push(format!("Search results:\n{}", lines.join("\n")));
                                }
                            }
                        }
                        Some("tool_result") => {
                            let (text, images) = tool_result_text(block.get("content"));
                            let is_error =
                                block.get("is_error").and_then(|v| v.as_bool()) == Some(true);
                            message.tool_results.push(NormToolResult {
                                tool_use_id: str_val(block.get("tool_use_id")),
                                content: vec![NormToolResultContent {
                                    text: if text.is_empty() {
                                        TOOL_IMAGE_PLACEHOLDER.to_string()
                                    } else {
                                        text
                                    },
                                }],
                                status: if is_error {
                                    "error".to_string()
                                } else {
                                    "success".to_string()
                                },
                            });
                            message.images.extend(images);
                        }
                        _ => {}
                    }
                }
            }

            message.text = texts.join("\n");
            messages.push(message);
        }
    }

    let mut tools = Vec::new();
    let mut server_search = false;
    if let Some(raw_tools) = body.get("tools").and_then(|v| v.as_array()) {
        for raw in raw_tools {
            let Some(tool) = as_record(Some(raw)) else {
                continue;
            };
            let name = str_val(tool.get("name"));
            if name.is_empty() {
                continue;
            }
            if str_val(tool.get("type")).starts_with("web_search_") {
                server_search = true;
                tools.push(web_search_tool_spec());
                continue;
            }
            tools.push(NormTool {
                name,
                description: str_val(tool.get("description")),
                schema: as_record(tool.get("input_schema"))
                    .cloned()
                    .unwrap_or_default(),
                managed: false,
            });
        }
    }

    const SEARCH_PREFIX: &str = "Perform a web search for the query:";
    let first_text = messages.first().map(|m| m.text.trim()).unwrap_or("");
    let server_search_query = if server_search
        && tools.len() == 1
        && first_text.starts_with(SEARCH_PREFIX)
    {
        let q = first_text[SEARCH_PREFIX.len()..].trim();
        if q.is_empty() {
            None
        } else {
            Some(q.to_string())
        }
    } else {
        None
    };

    let thinking_field = as_record(body.get("thinking"));
    let output_config = as_record(body.get("output_config"));
    let effort_str = output_config
        .and_then(|oc| oc.get("effort"))
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .filter(|s| !s.is_empty());

    let thinking = thinking_field
        .map(|tf| tf.get("type").and_then(|v| v.as_str()) != Some("disabled"))
        .unwrap_or(false);
    let thinking_budget = thinking_field
        .filter(|tf| tf.get("type").and_then(|v| v.as_str()) == Some("enabled"))
        .and_then(|tf| tf.get("budget_tokens"))
        .and_then(|v| v.as_u64());

    NormalizedRequest {
        model: str_val(body.get("model")),
        stream: body.get("stream").and_then(|v| v.as_bool()) == Some(true),
        system: anthropic_system(body.get("system")),
        messages,
        tools,
        max_tokens: body.get("max_tokens").and_then(|v| v.as_u64()),
        thinking,
        effort: effort_str,
        thinking_budget,
        web_search_max_uses: None,
        tools_disabled: false,
        server_search_query,
        server_search,
        tool_origins: None,
        session_hint: crate::proxy::session::anthropic_session_hint(body.get("metadata")),
    }
}

// ============ OpenAI → 中立结构 ============

fn open_ai_content(content: Option<&Value>) -> (String, Vec<KiroImage>) {
    let Some(c) = content else {
        return (String::new(), Vec::new());
    };
    if let Some(s) = c.as_str() {
        return (s.to_string(), Vec::new());
    }
    let Some(arr) = c.as_array() else {
        return (String::new(), Vec::new());
    };
    let mut texts = Vec::new();
    let mut images = Vec::new();
    for raw in arr {
        let Some(part) = as_record(Some(raw)) else {
            continue;
        };
        let ptype = part.get("type").and_then(|v| v.as_str());
        if ptype == Some("text") || ptype == Some("input_text") {
            let t = str_val(part.get("text"));
            if !t.is_empty() {
                texts.push(t);
            }
            continue;
        }
        let url_holder = as_record(part.get("image_url"));
        let url = url_holder
            .and_then(|u| u.get("url"))
            .and_then(|v| v.as_str())
            .or_else(|| part.get("image_url").and_then(|v| v.as_str()))
            .or_else(|| part.get("image").and_then(|v| v.as_str()))
            .unwrap_or("");
        if !url.is_empty() {
            if let Some(img) = image_from_data_url(url) {
                images.push(img);
            }
        }
    }
    (texts.join("\n"), images)
}

pub fn normalize_open_ai_request(body: &Map<String, Value>) -> NormalizedRequest {
    let mut system_texts = Vec::new();
    let mut messages: Vec<NormMessage> = Vec::new();

    if let Some(arr) = body.get("messages").and_then(|v| v.as_array()) {
        for raw in arr {
            let Some(item) = as_record(Some(raw)) else {
                continue;
            };
            let role = str_val(item.get("role"));

            if role == "system" || role == "developer" {
                let (t, _) = open_ai_content(item.get("content"));
                if !t.is_empty() {
                    system_texts.push(t);
                }
                continue;
            }

            if role == "tool" {
                let (text, images) = open_ai_content(item.get("content"));
                let tool_result = NormToolResult {
                    tool_use_id: str_val(item.get("tool_call_id")),
                    content: vec![NormToolResultContent {
                        text: if text.is_empty() {
                            TOOL_IMAGE_PLACEHOLDER.to_string()
                        } else {
                            text
                        },
                    }],
                    status: "success".to_string(),
                };
                let coalesce = messages
                    .last()
                    .map(|last| last.role == "user" && !last.tool_results.is_empty())
                    .unwrap_or(false);
                if coalesce {
                    let last = messages.last_mut().unwrap();
                    last.tool_results.push(tool_result);
                    last.images.extend(images);
                } else {
                    let mut msg = empty_message("user");
                    msg.tool_results.push(tool_result);
                    msg.images.extend(images);
                    messages.push(msg);
                }
                continue;
            }

            let mut msg = empty_message(if role == "assistant" {
                "assistant"
            } else {
                "user"
            });
            let (text, images) = open_ai_content(item.get("content"));
            msg.text = text;
            msg.images.extend(images);

            if let Some(calls) = item.get("tool_calls").and_then(|v| v.as_array()) {
                for raw_call in calls {
                    let Some(call) = as_record(Some(raw_call)) else {
                        continue;
                    };
                    let Some(fn_obj) = as_record(call.get("function")) else {
                        continue;
                    };
                    let args_str = str_val(fn_obj.get("arguments"));
                    let input = if args_str.is_empty() {
                        Map::new()
                    } else {
                        serde_json::from_str::<Value>(&args_str)
                            .ok()
                            .and_then(|v| v.as_object().cloned())
                            .unwrap_or_default()
                    };
                    msg.tool_uses.push(NormToolUse {
                        tool_use_id: str_val(call.get("id")),
                        name: str_val(fn_obj.get("name")),
                        input,
                    });
                }
            }
            messages.push(msg);
        }
    }

    let mut tools = Vec::new();
    if let Some(raw_tools) = body.get("tools").and_then(|v| v.as_array()) {
        for raw in raw_tools {
            let Some(tool) = as_record(Some(raw)) else {
                continue;
            };
            let fn_obj = as_record(tool.get("function")).unwrap_or(tool);
            let name = str_val(fn_obj.get("name"));
            if name.is_empty() {
                continue;
            }
            tools.push(NormTool {
                name,
                description: str_val(fn_obj.get("description")),
                schema: as_record(fn_obj.get("parameters"))
                    .cloned()
                    .unwrap_or_default(),
                managed: false,
            });
        }
    }

    let reasoning_effort = str_val(body.get("reasoning_effort"));
    let effort = if reasoning_effort.is_empty() {
        None
    } else {
        Some(reasoning_effort.clone())
    };
    let thinking = !reasoning_effort.is_empty() && reasoning_effort != "none";

    NormalizedRequest {
        model: str_val(body.get("model")),
        stream: body.get("stream").and_then(|v| v.as_bool()) == Some(true),
        system: system_texts.join("\n"),
        messages,
        tools,
        max_tokens: body
            .get("max_tokens")
            .and_then(|v| v.as_u64())
            .or_else(|| body.get("max_completion_tokens").and_then(|v| v.as_u64())),
        thinking,
        effort,
        thinking_budget: None,
        web_search_max_uses: None,
        tools_disabled: false,
        server_search_query: None,
        server_search: false,
        tool_origins: None,
        session_hint: crate::proxy::session::open_ai_session_hint(body),
    }
}

// ============ 中立结构 → Kiro payload ============

pub type ToolNameMap = HashMap<String, String>;

fn shorten_tool_name(name: &str, map: &mut ToolNameMap) -> String {
    let mut safe: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if safe.is_empty() {
        safe = "tool".to_string();
    }
    let taken = map.get(&safe);
    if safe.len() > TOOL_NAME_LIMIT || (taken.is_some() && taken.map(String::as_str) != Some(name))
    {
        let mut hasher = Sha256::new();
        hasher.update(name.as_bytes());
        let hash = hex::encode(hasher.finalize());
        let prefix = &safe[..safe.len().min(TOOL_NAME_LIMIT - 9)];
        safe = format!("{prefix}_{}", &hash[..8]);
    }
    map.insert(safe.clone(), name.to_string());
    safe
}

fn normalize_schema(schema: &Map<String, Value>) -> Map<String, Value> {
    let mut out = schema.clone();
    if !matches!(out.get("type"), Some(Value::String(_))) {
        out.insert("type".to_string(), json!("object"));
    }
    if !matches!(out.get("properties"), Some(Value::Object(_))) {
        out.insert("properties".to_string(), Value::Object(Map::new()));
    }
    let required: Vec<Value> = out
        .get("required")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter(|v| v.is_string())
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    out.insert("required".to_string(), Value::Array(required));
    out
}

fn build_tools(
    tools: &[NormTool],
    history_tool_names: &[String],
    map: &mut ToolNameMap,
) -> Vec<Value> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for tool in tools {
        let name = shorten_tool_name(&tool.name, map);
        let lower = name.to_lowercase();
        if !seen.insert(lower) {
            continue;
        }
        let desc_raw = if tool.description.is_empty() {
            format!("Tool: {}", tool.name)
        } else {
            tool.description.clone()
        };
        let desc = truncate_chars(&desc_raw, TOOL_DESC_LIMIT);
        out.push(json!({
            "toolSpecification": {
                "name": name,
                "description": desc,
                "inputSchema": { "json": Value::Object(normalize_schema(&tool.schema)) }
            }
        }));
    }

    for raw in history_tool_names {
        let name = shorten_tool_name(raw, map);
        let lower = name.to_lowercase();
        if !seen.insert(lower) {
            continue;
        }
        out.push(json!({
            "toolSpecification": {
                "name": name,
                "description": "Tool used in conversation history",
                "inputSchema": {
                    "json": {
                        "type": "object",
                        "properties": {},
                        "required": [],
                        "additionalProperties": true
                    }
                }
            }
        }));
    }

    out
}

fn merge_messages(messages: &[NormMessage]) -> Vec<NormMessage> {
    let mut out: Vec<NormMessage> = Vec::new();
    for message in messages {
        if let Some(last) = out.last_mut() {
            if last.role == message.role {
                let mut joined = Vec::new();
                if !last.text.is_empty() {
                    joined.push(last.text.clone());
                }
                if !message.text.is_empty() {
                    joined.push(message.text.clone());
                }
                last.text = joined.join("\n");
                last.images.extend(message.images.clone());
                last.tool_uses.extend(message.tool_uses.clone());
                last.tool_results.extend(message.tool_results.clone());
                continue;
            }
        }
        out.push(message.clone());
    }
    out
}

fn narrate_tool_results(results: &[NormToolResult], tool_names: &HashMap<String, String>) -> String {
    if results.is_empty() {
        return String::new();
    }
    let body = results
        .iter()
        .map(|result| {
            let text = result
                .content
                .iter()
                .map(|c| c.text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            if let Some(name) = tool_names.get(&result.tool_use_id) {
                let display = if text.is_empty() { "(no output)" } else { &text };
                format!("[{name}] {display}")
            } else {
                text
            }
        })
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    if body.is_empty() {
        String::new()
    } else {
        format!("Tool results:\n\n{}", truncate_chars(&body, 4000))
    }
}

fn strip_polluted_tool_text(text: &str) -> String {
    static POLLUTED_TOOL_TEXT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\[Called tool [^\]]*\]").unwrap());
    static MULTI_NEWLINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n{3,}").unwrap());

    if !text.contains("[Called tool ") {
        return text.to_string();
    }
    let cleaned = POLLUTED_TOOL_TEXT.replace_all(text, "");
    let collapsed = MULTI_NEWLINE.replace_all(&cleaned, "\n\n");
    collapsed.trim().to_string()
}

fn user_content(message: &NormMessage, tool_names: &HashMap<String, String>) -> String {
    let mut parts = Vec::new();
    if !message.text.is_empty() {
        parts.push(message.text.clone());
    }
    let narrated = narrate_tool_results(&message.tool_results, tool_names);
    if !narrated.is_empty() {
        parts.push(narrated);
    }
    let text = parts.join("\n\n");
    if !text.is_empty() {
        return text;
    }
    if !message.images.is_empty() {
        IMAGE_ONLY_TEXT.to_string()
    } else {
        EMPTY_TEXT.to_string()
    }
}

fn real_text(value: Option<&Value>) -> String {
    let text = str_val(value).trim().to_string();
    if text == EMPTY_TEXT {
        String::new()
    } else {
        text
    }
}

fn join_user_text(prev: &str, next: &str) -> String {
    if next.is_empty() || prev == next || prev.ends_with(&format!("\n\n{next}")) {
        return prev.to_string();
    }
    if prev.is_empty() {
        next.to_string()
    } else {
        format!("{prev}\n\n{next}")
    }
}

struct HistoryTail {
    text: String,
    images: Vec<Value>,
}

fn normalize_history(history: &mut Vec<Value>, model_id: Option<&str>) -> HistoryTail {
    let mut kept: Vec<Value> = Vec::new();
    for item in history.drain(..) {
        if let Some(assistant) = item.get("assistantResponseMessage").and_then(|v| v.as_object()) {
            let has_tool_uses = assistant
                .get("toolUses")
                .map(|v| v.is_array())
                .unwrap_or(false);
            let hollow = !has_tool_uses && real_text(assistant.get("content")).is_empty();
            if hollow {
                continue;
            }
            let prev_is_assistant = kept
                .last()
                .and_then(|k| k.get("assistantResponseMessage"))
                .is_some();
            if kept.is_empty() || prev_is_assistant {
                let mut umsg = Map::new();
                umsg.insert("content".to_string(), json!(EMPTY_TEXT));
                if let Some(m) = model_id {
                    umsg.insert("modelId".to_string(), json!(m));
                }
                umsg.insert("origin".to_string(), json!("AI_EDITOR"));
                kept.push(json!({ "userInputMessage": Value::Object(umsg) }));
            }
            kept.push(item);
            continue;
        }

        let user_obj = item.get("userInputMessage").and_then(|v| v.as_object());
        let prev_has_user = kept
            .last()
            .and_then(|k| k.get("userInputMessage"))
            .is_some();
        if let (Some(user), true) = (user_obj, prev_has_user) {
            let prev_user = kept
                .last_mut()
                .unwrap()
                .get_mut("userInputMessage")
                .unwrap()
                .as_object_mut()
                .unwrap();
            let joined = join_user_text(
                &real_text(prev_user.get("content")),
                &real_text(user.get("content")),
            );
            prev_user.insert(
                "content".to_string(),
                json!(if joined.is_empty() { EMPTY_TEXT } else { &joined }),
            );
            let mut merged_images: Vec<Value> = prev_user
                .get("images")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            if let Some(u_imgs) = user.get("images").and_then(|v| v.as_array()) {
                merged_images.extend(u_imgs.iter().cloned());
            }
            if !merged_images.is_empty() {
                prev_user.insert("images".to_string(), Value::Array(merged_images));
            }
            continue;
        }
        kept.push(item);
    }

    let mut tail = HistoryTail {
        text: String::new(),
        images: Vec::new(),
    };
    let last_is_user = kept
        .last()
        .and_then(|k| k.get("userInputMessage"))
        .is_some();
    if last_is_user {
        if let Some(last_item) = kept.pop() {
            if let Some(last_user) = last_item.get("userInputMessage").and_then(|v| v.as_object()) {
                tail.text = real_text(last_user.get("content"));
                tail.images = last_user
                    .get("images")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
            }
        }
    }
    *history = kept;
    tail
}

fn unique_by_tool_use_id_res(items: &[NormToolResult]) -> Vec<NormToolResult> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in items {
        if item.tool_use_id.is_empty() || seen.insert(item.tool_use_id.clone()) {
            out.push(item.clone());
        }
    }
    out
}

pub struct BuiltPayload {
    pub payload: Map<String, Value>,
    pub tool_name_map: ToolNameMap,
    pub estimated_input_tokens: u64,
}

fn kiro_tool_use_id(id: &str) -> String {
    static VALID_ID_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{1,64}$").unwrap());
    if VALID_ID_RE.is_match(id) {
        return id.to_string();
    }
    use sha2::{Digest, Sha256};
    let digest = hex::encode(Sha256::digest(id.as_bytes()));
    let prefix_len = TOOL_USE_ID_LIMIT - "toolu_".len();
    format!("toolu_{}", &digest[..prefix_len])
}

fn tool_result_text_joined(result: &NormToolResult) -> String {
    result
        .content
        .iter()
        .map(|c| c.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// 结构化模式的消息预处理：保持每条历史轮次稳定，仅按规则清洗并合并相邻同角色。
fn prepare_structured_messages(messages: &[NormMessage]) -> Vec<NormMessage> {
    let mut cleaned: Vec<NormMessage> = Vec::new();
    for message in messages {
        if message.role == "assistant" {
            let text = strip_polluted_tool_text(&message.text);
            if text.trim().is_empty() && message.tool_uses.is_empty() {
                continue;
            }
            cleaned.push(NormMessage {
                role: "assistant".to_string(),
                text,
                images: Vec::new(),
                tool_uses: message
                    .tool_uses
                    .iter()
                    .map(|tool| NormToolUse {
                        tool_use_id: kiro_tool_use_id(&tool.tool_use_id),
                        name: tool.name.clone(),
                        input: tool.input.clone(),
                    })
                    .collect(),
                tool_results: Vec::new(),
            });
            continue;
        }
        cleaned.push(NormMessage {
            role: "user".to_string(),
            text: message.text.clone(),
            images: message.images.clone(),
            tool_uses: Vec::new(),
            tool_results: message
                .tool_results
                .iter()
                .map(|result| NormToolResult {
                    tool_use_id: kiro_tool_use_id(&result.tool_use_id),
                    content: result.content.clone(),
                    status: result.status.clone(),
                })
                .collect(),
        });
    }
    merge_messages(&cleaned)
}

/// 工具结果按相邻助手调用的 ID 去重排序，缺失时补错误结果；孤立结果去重后转为文本。
fn pair_tool_turns(messages: Vec<NormMessage>) -> Vec<NormMessage> {
    let mut out: Vec<NormMessage> = Vec::new();
    let mut seen_uses: HashSet<String> = HashSet::new();
    let mut answered: HashMap<String, String> = HashMap::new();
    let mut names: HashMap<String, String> = HashMap::new();
    let mut pending: Vec<NormToolUse> = Vec::new();

    for message in messages {
        if message.role == "assistant" {
            let mut tool_uses = Vec::new();
            for tool in message.tool_uses {
                if !seen_uses.insert(tool.tool_use_id.clone()) {
                    continue;
                }
                if !tool.name.is_empty() {
                    names.insert(tool.tool_use_id.clone(), tool.name.clone());
                }
                tool_uses.push(tool);
            }
            pending = tool_uses.clone();
            out.push(NormMessage {
                tool_uses,
                ..message
            });
            continue;
        }

        let results = unique_by_tool_use_id_res(&message.tool_results);
        let mut by_id: HashMap<String, NormToolResult> = HashMap::new();
        for r in &results {
            by_id.insert(r.tool_use_id.clone(), r.clone());
        }
        let tool_results: Vec<NormToolResult> = pending
            .iter()
            .map(|tool| {
                by_id.get(&tool.tool_use_id).cloned().unwrap_or_else(|| {
                    NormToolResult {
                        tool_use_id: tool.tool_use_id.clone(),
                        content: vec![NormToolResultContent {
                            text: CANCELLED_TOOL_RESULT.to_string(),
                        }],
                        status: "error".to_string(),
                    }
                })
            })
            .collect();
        let pending_ids: HashSet<String> =
            pending.iter().map(|t| t.tool_use_id.clone()).collect();
        let stray: Vec<NormToolResult> = results
            .iter()
            .filter(|result| {
                !pending_ids.contains(&result.tool_use_id)
                    && answered.get(&result.tool_use_id).map(String::as_str)
                        != Some(tool_result_text_joined(result).as_str())
            })
            .cloned()
            .collect();
        for result in &results {
            answered.insert(result.tool_use_id.clone(), tool_result_text_joined(result));
        }

        let mut parts = Vec::new();
        if !message.text.trim().is_empty() {
            parts.push(message.text);
        }
        let narrated = narrate_tool_results(&stray, &names);
        if !narrated.is_empty() {
            parts.push(narrated);
        }
        out.push(NormMessage {
            role: message.role,
            text: parts.join("\n\n"),
            images: message.images,
            tool_uses: message.tool_uses,
            tool_results,
        });
        pending.clear();
    }
    out
}

fn structured_user_content(message: &NormMessage) -> String {
    if !message.text.is_empty() {
        return message.text.clone();
    }
    if !message.images.is_empty() && message.tool_results.is_empty() {
        IMAGE_ONLY_TEXT.to_string()
    } else {
        EMPTY_TEXT.to_string()
    }
}

struct Turns {
    content: String,
    images: Vec<KiroImage>,
    tool_results: Vec<NormToolResult>,
    tools: Vec<Value>,
}

/// 以结构化历史保留全部轮次的工具调用与结果，保持前缀稳定以利提示缓存命中。
fn build_structured_turns(
    history: &mut Vec<Value>,
    past: &[NormMessage],
    last: &NormMessage,
    declared_tools: &[NormTool],
    send_model_id: Option<&str>,
    tool_name_map: &mut ToolNameMap,
) -> Turns {
    let mut seq: Vec<NormMessage> = Vec::with_capacity(past.len() + 2);
    if past.first().map(|m| m.role.as_str()) == Some("assistant") {
        seq.push(empty_message("user"));
    }
    seq.extend(past.iter().cloned());
    let current = if last.role == "user" {
        last.clone()
    } else {
        let mut u = empty_message("user");
        u.text = last.text.clone();
        u
    };
    seq.push(current);

    let mut paired = pair_tool_turns(seq);
    let now = paired.pop().unwrap_or_else(|| empty_message("user"));

    let mut referenced: Vec<String> = Vec::new();
    let mut ref_seen: HashSet<String> = HashSet::new();
    for message in &paired {
        for tool in &message.tool_uses {
            if !tool.name.is_empty() && ref_seen.insert(tool.name.clone()) {
                referenced.push(tool.name.clone());
            }
        }
    }
    let tools = build_tools(declared_tools, &referenced, tool_name_map);

    for message in paired {
        if message.role == "user" {
            let mut umsg = Map::new();
            umsg.insert("content".to_string(), json!(structured_user_content(&message)));
            if let Some(m) = send_model_id {
                umsg.insert("modelId".to_string(), json!(m));
            }
            umsg.insert("origin".to_string(), json!("AI_EDITOR"));
            if !message.images.is_empty() {
                umsg.insert(
                    "images".to_string(),
                    serde_json::to_value(&message.images).unwrap_or(Value::Array(Vec::new())),
                );
            }
            if !message.tool_results.is_empty() {
                umsg.insert(
                    "userInputMessageContext".to_string(),
                    json!({
                        "toolResults": serde_json::to_value(&message.tool_results)
                            .unwrap_or(Value::Array(Vec::new()))
                    }),
                );
            }
            history.push(json!({ "userInputMessage": Value::Object(umsg) }));
            continue;
        }
        let mut amsg = Map::new();
        let content = if message.text.trim().is_empty() {
            EMPTY_ASSISTANT_TEXT
        } else {
            &message.text
        };
        amsg.insert("content".to_string(), json!(content));
        if !message.tool_uses.is_empty() {
            let tu: Vec<Value> = message
                .tool_uses
                .iter()
                .map(|tool| {
                    json!({
                        "toolUseId": tool.tool_use_id,
                        "name": shorten_tool_name(&tool.name, tool_name_map),
                        "input": Value::Object(tool.input.clone())
                    })
                })
                .collect();
            amsg.insert("toolUses".to_string(), Value::Array(tu));
        }
        history.push(json!({ "assistantResponseMessage": Value::Object(amsg) }));
    }

    Turns {
        content: structured_user_content(&now),
        images: now.images,
        tool_results: now.tool_results,
        tools,
    }
}

/// 禁用工具调用时将工具轮次压成文本，避免历史引用未声明的工具。
fn build_flattened_turns(
    history: &mut Vec<Value>,
    past: &[NormMessage],
    last: &NormMessage,
    send_model_id: Option<&str>,
) -> Turns {
    let mut current = last.clone();
    current.tool_results = unique_by_tool_use_id_res(&last.tool_results);

    let mut tool_names: HashMap<String, String> = HashMap::new();
    for message in past {
        for tool in &message.tool_uses {
            if !tool.tool_use_id.is_empty() && !tool.name.is_empty() {
                tool_names.insert(tool.tool_use_id.clone(), tool.name.clone());
            }
        }
    }
    for message in past {
        if message.role == "user" {
            let mut umsg = Map::new();
            umsg.insert("content".to_string(), json!(user_content(message, &tool_names)));
            if let Some(m) = send_model_id {
                umsg.insert("modelId".to_string(), json!(m));
            }
            umsg.insert("origin".to_string(), json!("AI_EDITOR"));
            if !message.images.is_empty() {
                umsg.insert(
                    "images".to_string(),
                    serde_json::to_value(&message.images).unwrap_or(Value::Array(Vec::new())),
                );
            }
            history.push(json!({ "userInputMessage": Value::Object(umsg) }));
            continue;
        }
        let cleaned = strip_polluted_tool_text(&message.text);
        let content = if cleaned.is_empty() {
            EMPTY_TEXT.to_string()
        } else {
            cleaned
        };
        history.push(json!({ "assistantResponseMessage": { "content": content } }));
    }

    let tail = normalize_history(history, send_model_id);
    let cur_user_text = user_content(&current, &tool_names);
    let combined_content = match (tail.text.is_empty(), cur_user_text.is_empty()) {
        (true, true) => String::new(),
        (true, false) => cur_user_text,
        (false, true) => tail.text,
        (false, false) => format!("{}\n\n{cur_user_text}", tail.text),
    };
    let mut images: Vec<KiroImage> = tail
        .images
        .into_iter()
        .filter_map(|v| serde_json::from_value(v).ok())
        .collect();
    images.extend(current.images);
    Turns {
        content: combined_content,
        images,
        tool_results: Vec::new(),
        tools: Vec::new(),
    }
}

fn message_tokens(message: &NormMessage) -> u64 {
    let mut sum = estimate_tokens(&message.text) + if message.images.is_empty() { 0 } else { 800 };
    for result in &message.tool_results {
        sum += estimate_tokens(&tool_result_text_joined(result));
    }
    for tool in &message.tool_uses {
        if let Ok(s) = serde_json::to_string(&Value::Object(tool.input.clone())) {
            sum += estimate_tokens(&s);
        }
    }
    sum
}

pub fn build_kiro_payload(
    request: &NormalizedRequest,
    model_id: &str,
    profile_arn: Option<&str>,
    additional_model_request_fields: Option<&Value>,
    max_payload_bytes: Option<usize>,
) -> BuiltPayload {
    build_kiro_payload_with_session(
        request,
        model_id,
        profile_arn,
        additional_model_request_fields,
        max_payload_bytes,
        None,
    )
}

pub fn build_kiro_payload_with_session(
    request: &NormalizedRequest,
    model_id: &str,
    profile_arn: Option<&str>,
    additional_model_request_fields: Option<&Value>,
    max_payload_bytes: Option<usize>,
    session_ids: Option<(&str, &str)>,
) -> BuiltPayload {
    let max_bytes = max_payload_bytes.unwrap_or(DEFAULT_PAYLOAD_BYTES);
    let mut tool_name_map: ToolNameMap = HashMap::new();
    let structured = !request.tools_disabled;
    let merged = if structured {
        prepare_structured_messages(&request.messages)
    } else {
        merge_messages(&request.messages)
    };

    let last_user_index = merged.iter().rposition(|m| m.role == "user");
    let list: &[NormMessage] = if !merged.is_empty()
        && merged.last().unwrap().role != "user"
        && last_user_index.is_some()
    {
        &merged[..=last_user_index.unwrap()]
    } else {
        &merged
    };

    let last = list.last().cloned().unwrap_or_else(|| empty_message("user"));
    let past = if list.len() > 1 {
        &list[..list.len() - 1]
    } else {
        &[]
    };

    let send_model_id = if !model_id.is_empty() && model_id != "auto" {
        Some(model_id)
    } else {
        None
    };

    let mut history: Vec<Value> = Vec::new();
    let system_text = crate::proxy::session::drop_billing_header(&request.system)
        .trim()
        .to_string();
    if !system_text.is_empty() {
        let mut sys_msg = Map::new();
        sys_msg.insert("content".to_string(), json!(system_text));
        if let Some(m) = send_model_id {
            sys_msg.insert("modelId".to_string(), json!(m));
        }
        sys_msg.insert("origin".to_string(), json!("AI_EDITOR"));
        history.push(json!({ "userInputMessage": Value::Object(sys_msg) }));
        history.push(json!({ "assistantResponseMessage": { "content": PRIMING_REPLY } }));
    }

    let turns = if structured {
        build_structured_turns(
            &mut history,
            past,
            &last,
            &request.tools,
            send_model_id,
            &mut tool_name_map,
        )
    } else {
        build_flattened_turns(&mut history, past, &last, send_model_id)
    };

    let mut context = Map::new();
    if !turns.tools.is_empty() {
        context.insert("tools".to_string(), Value::Array(turns.tools));
    }
    if !turns.tool_results.is_empty() {
        context.insert(
            "toolResults".to_string(),
            serde_json::to_value(&turns.tool_results).unwrap_or(Value::Array(Vec::new())),
        );
    }

    let mut user_input_message = Map::new();
    user_input_message.insert("content".to_string(), json!(turns.content));
    if let Some(m) = send_model_id {
        user_input_message.insert("modelId".to_string(), json!(m));
    }
    user_input_message.insert("origin".to_string(), json!("AI_EDITOR"));
    user_input_message.insert("userInputMessageContext".to_string(), Value::Object(context));
    if !turns.images.is_empty() {
        user_input_message.insert(
            "images".to_string(),
            serde_json::to_value(&turns.images).unwrap_or(Value::Array(Vec::new())),
        );
    }

    let (conv_id, cont_id) = match session_ids {
        Some((cid, aid)) => (cid.to_string(), aid.to_string()),
        None => (Uuid::new_v4().to_string(), Uuid::new_v4().to_string()),
    };

    let mut conv_state = Map::new();
    conv_state.insert("agentContinuationId".to_string(), json!(cont_id));
    conv_state.insert("agentTaskType".to_string(), json!("vibe"));
    conv_state.insert("chatTriggerType".to_string(), json!("MANUAL"));
    conv_state.insert("conversationId".to_string(), json!(conv_id));
    conv_state.insert(
        "currentMessage".to_string(),
        json!({ "userInputMessage": Value::Object(user_input_message) }),
    );
    if !history.is_empty() {
        conv_state.insert("history".to_string(), Value::Array(history));
    }

    let mut payload = Map::new();
    payload.insert("conversationState".to_string(), Value::Object(conv_state));
    if let Some(arn) = profile_arn.filter(|s| !s.is_empty()) {
        payload.insert("profileArn".to_string(), json!(arn));
    }
    if let Some(amrf) = additional_model_request_fields {
        payload.insert("additionalModelRequestFields".to_string(), amrf.clone());
    }

    truncate_history(&mut payload, max_bytes);

    let estimated_input_tokens = estimate_tokens(&system_text)
        + list.iter().map(message_tokens).sum::<u64>()
        + request
            .tools
            .iter()
            .map(|t| estimate_tokens(&format!("{}{}", t.name, t.description)))
            .sum::<u64>();

    BuiltPayload {
        payload,
        tool_name_map,
        estimated_input_tokens,
    }
}

fn json_byte_len(value: &Value) -> usize {
    serde_json::to_string(value).map(|s| s.len()).unwrap_or(0)
}

fn truncate_history(payload: &mut Map<String, Value>, max_bytes: usize) {
    let mut bytes = serde_json::to_string(payload).map(|s| s.len()).unwrap_or(0);
    if bytes <= max_bytes {
        return;
    }

    let Some(state) = payload
        .get_mut("conversationState")
        .and_then(|v| v.as_object_mut())
    else {
        return;
    };
    let Some(history) = state.get_mut("history").and_then(|v| v.as_array_mut()) else {
        return;
    };
    if history.is_empty() {
        return;
    }

    let has_priming = history
        .get(1)
        .and_then(|v| v.get("assistantResponseMessage"))
        .and_then(|v| v.get("content"))
        .and_then(|v| v.as_str())
        == Some(PRIMING_REPLY);
    let start_idx: usize = if has_priming { 2 } else { 0 };

    let mut truncated = 0usize;
    if history.len() > start_idx + 4 {
        let end_idx = history.len() - 4;
        for item in history.iter_mut().take(end_idx).skip(start_idx) {
            let Some(item_obj) = item.as_object_mut() else {
                continue;
            };
            let msg_obj = if item_obj.contains_key("userInputMessage") {
                item_obj
                    .get_mut("userInputMessage")
                    .and_then(|v| v.as_object_mut())
            } else {
                item_obj
                    .get_mut("assistantResponseMessage")
                    .and_then(|v| v.as_object_mut())
            };
            let Some(message) = msg_obj else {
                continue;
            };
            let content = message
                .get("content")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let char_len = content.chars().count();
            if char_len <= HISTORY_TRUNCATE_CHARS {
                continue;
            }
            let next = format!(
                "{}\n\n[Truncated by proxy: original {} chars]",
                truncate_chars(&content, HISTORY_TRUNCATE_CHARS),
                char_len
            );
            let old_len = json_byte_len(&Value::String(content));
            let new_len = json_byte_len(&Value::String(next.clone()));
            bytes = bytes.saturating_add(new_len).saturating_sub(old_len);
            message.insert("content".to_string(), Value::String(next));
            truncated += 1;
            if bytes <= max_bytes {
                break;
            }
        }
    }

    let mut dropped = 0usize;
    while bytes > max_bytes {
        if history.len().saturating_sub(start_idx) <= 4 {
            break;
        }
        let b0 = json_byte_len(&history[start_idx]);
        let b1 = json_byte_len(&history[start_idx + 1]);
        bytes = bytes.saturating_sub(b0 + b1 + 2);
        history.drain(start_idx..start_idx + 2);
        dropped += 2;
    }

    if dropped > 0 {
        if let Some(first) = history
            .get_mut(start_idx)
            .and_then(|v| v.get_mut("userInputMessage"))
            .and_then(|v| v.as_object_mut())
        {
            let before_val = first.get("content").cloned().unwrap_or(json!(""));
            let before_str = before_val.as_str().unwrap_or("");
            let real = real_text(Some(&before_val));
            let next = if real.is_empty() {
                TRUNCATED_NOTE.to_string()
            } else {
                format!("{TRUNCATED_NOTE}\n\n{real}")
            };
            let old_len = json_byte_len(&Value::String(before_str.to_string()));
            let new_len = json_byte_len(&Value::String(next.clone()));
            bytes = bytes.saturating_add(new_len).saturating_sub(old_len);
            first.insert("content".to_string(), Value::String(next));
        }
    }

    if truncated > 0 || dropped > 0 {
        log(
            "info",
            &format!(
                "[Proxy] 请求体超过 {}KB：截断 {} 条旧消息，丢弃 {} 条旧历史，现为 {}KB",
                (max_bytes as f64 / 1024.0).round() as usize,
                truncated,
                dropped,
                (bytes as f64 / 1024.0).round() as usize
            ),
        );
    }
}

// ============ Kiro 事件 → 客户端 SSE ============

#[derive(Debug, Clone)]
pub struct StreamToolCall {
    pub tool_use_id: String,
    pub name: String,
    pub input: Map<String, Value>,
}

pub fn repair_patch_call(mut call: StreamToolCall) -> StreamToolCall {
    let mut changed = false;
    for value in call.input.values_mut() {
        let Some(s) = value.as_str() else {
            continue;
        };
        if !s.contains("*** Begin Patch") || !s.contains("*** Add File:") {
            continue;
        }
        let mut in_add = false;
        let mut lines = Vec::new();
        for line in s.split('\n') {
            if line.starts_with("*** ") {
                in_add = line.starts_with("*** Add File:");
                lines.push(line.to_string());
            } else if in_add && line.starts_with(" +") {
                changed = true;
                lines.push(line[1..].to_string());
            } else {
                lines.push(line.to_string());
            }
        }
        *value = Value::String(lines.join("\n"));
    }
    if changed {
        log(
            "debug",
            &format!(
                "[Proxy] 已修正 {} 补丁里新建文件的行前缀（「 +」→「+」）",
                call.name
            ),
        );
    }
    call
}

#[derive(Debug, Clone, Default)]
pub struct StreamUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct WebSearchResultBlockItem {
    #[serde(rename = "type")]
    pub item_type: &'static str,
    pub title: String,
    pub url: String,
    pub encrypted_content: String,
    pub page_age: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ServerSearchBlock {
    pub id: String,
    pub query: String,
    pub results: Vec<WebSearchResultBlockItem>,
}

pub fn normalize_stop_reason(raw: &str, has_tool_calls: bool) -> String {
    let value = raw.to_lowercase();
    if value.contains("max_token")
        || value.contains("max_output_token")
        || value == "length"
        || value.contains("context_window")
    {
        return "max_tokens".to_string();
    }
    if has_tool_calls || value.contains("tool") {
        return "tool_use".to_string();
    }
    if value.contains("stop_sequence") {
        return "stop_sequence".to_string();
    }
    "end_turn".to_string()
}

fn open_ai_finish_reason(stop_reason: &str) -> &'static str {
    if stop_reason == "tool_use" {
        "tool_calls"
    } else if stop_reason == "max_tokens" {
        "length"
    } else {
        "stop"
    }
}

// ============ SSE Writers ============

pub struct SseCore {
    pub tx: mpsc::UnboundedSender<Bytes>,
    pub model: String,
    pub started: bool,
    pub ended: bool,
    pub last_write_at: i64,
}

impl SseCore {
    pub fn new(tx: mpsc::UnboundedSender<Bytes>, model: String) -> Self {
        Self {
            tx,
            model,
            started: false,
            ended: false,
            last_write_at: 0,
        }
    }

    pub fn write_raw(&mut self, frame: &str) {
        if self.ended {
            return;
        }
        let _ = self.tx.send(Bytes::from(frame.to_string()));
        self.started = true;
        self.last_write_at = now_ms();
    }

    pub fn write_event(&mut self, event: Option<&str>, data: &Value) {
        let payload = serde_json::to_string(data).unwrap_or_else(|_| "{}".to_string());
        let frame = match event {
            Some(ev) => format!("event: {ev}\ndata: {payload}\n\n"),
            None => format!("data: {payload}\n\n"),
        };
        self.write_raw(&frame);
    }

    pub fn write_data_str(&mut self, event: Option<&str>, payload: &str) {
        let frame = match event {
            Some(ev) => format!("event: {ev}\ndata: {payload}\n\n"),
            None => format!("data: {payload}\n\n"),
        };
        self.write_raw(&frame);
    }
}

pub struct AnthropicSseState {
    pub core: SseCore,
    message_id: String,
    block_index: i32,
    open_block: Option<&'static str>, // "text" | "thinking" | "tool"
}

impl AnthropicSseState {
    pub fn new(tx: mpsc::UnboundedSender<Bytes>, model: String) -> Self {
        Self {
            core: SseCore::new(tx, model),
            message_id: format!("msg_{}", Uuid::new_v4().simple()),
            block_index: -1,
            open_block: None,
        }
    }

    pub fn start(&mut self, input_tokens: u64) {
        let model = self.core.model.clone();
        let message_id = self.message_id.clone();
        self.core.write_event(
            Some("message_start"),
            &json!({
                "type": "message_start",
                "message": {
                    "id": message_id,
                    "type": "message",
                    "role": "assistant",
                    "content": [],
                    "model": model,
                    "stop_reason": null,
                    "stop_sequence": null,
                    "usage": { "input_tokens": input_tokens, "output_tokens": 1 }
                }
            }),
        );
    }

    fn close_block(&mut self) {
        if self.open_block.is_none() {
            return;
        }
        let idx = self.block_index;
        self.core.write_event(
            Some("content_block_stop"),
            &json!({ "type": "content_block_stop", "index": idx }),
        );
        self.open_block = None;
    }

    fn open_text_block(&mut self) {
        if self.open_block == Some("text") {
            return;
        }
        self.close_block();
        self.block_index += 1;
        self.open_block = Some("text");
        let idx = self.block_index;
        self.core.write_event(
            Some("content_block_start"),
            &json!({
                "type": "content_block_start",
                "index": idx,
                "content_block": { "type": "text", "text": "" }
            }),
        );
    }

    pub fn text(&mut self, delta: &str) {
        if delta.is_empty() {
            return;
        }
        self.open_text_block();
        let idx = self.block_index;
        self.core.write_event(
            Some("content_block_delta"),
            &json!({
                "type": "content_block_delta",
                "index": idx,
                "delta": { "type": "text_delta", "text": delta }
            }),
        );
    }

    pub fn thinking(&mut self, delta: &str) {
        if delta.is_empty() {
            return;
        }
        if self.open_block != Some("thinking") {
            self.close_block();
            self.block_index += 1;
            self.open_block = Some("thinking");
            let idx = self.block_index;
            self.core.write_event(
                Some("content_block_start"),
                &json!({
                    "type": "content_block_start",
                    "index": idx,
                    "content_block": { "type": "thinking", "thinking": "" }
                }),
            );
        }
        let idx = self.block_index;
        self.core.write_event(
            Some("content_block_delta"),
            &json!({
                "type": "content_block_delta",
                "index": idx,
                "delta": { "type": "thinking_delta", "thinking": delta }
            }),
        );
    }

    pub fn tool_call(&mut self, call: &StreamToolCall) {
        self.close_block();
        self.block_index += 1;
        let idx = self.block_index;
        self.core.write_event(
            Some("content_block_start"),
            &json!({
                "type": "content_block_start",
                "index": idx,
                "content_block": {
                    "type": "tool_use",
                    "id": call.tool_use_id,
                    "name": call.name,
                    "input": {}
                }
            }),
        );
        let partial_json =
            serde_json::to_string(&Value::Object(call.input.clone())).unwrap_or_else(|_| "{}".to_string());
        self.core.write_event(
            Some("content_block_delta"),
            &json!({
                "type": "content_block_delta",
                "index": idx,
                "delta": { "type": "input_json_delta", "partial_json": partial_json }
            }),
        );
        self.core.write_event(
            Some("content_block_stop"),
            &json!({ "type": "content_block_stop", "index": idx }),
        );
    }

    pub fn server_search(&mut self, block: &ServerSearchBlock) {
        self.close_block();
        self.block_index += 1;
        let idx1 = self.block_index;
        self.core.write_event(
            Some("content_block_start"),
            &json!({
                "type": "content_block_start",
                "index": idx1,
                "content_block": {
                    "type": "server_tool_use",
                    "id": block.id,
                    "name": "web_search",
                    "input": { "query": block.query }
                }
            }),
        );
        self.core.write_event(
            Some("content_block_stop"),
            &json!({ "type": "content_block_stop", "index": idx1 }),
        );

        self.block_index += 1;
        let idx2 = self.block_index;
        self.core.write_event(
            Some("content_block_start"),
            &json!({
                "type": "content_block_start",
                "index": idx2,
                "content_block": {
                    "type": "web_search_tool_result",
                    "tool_use_id": block.id,
                    "content": block.results
                }
            }),
        );
        self.core.write_event(
            Some("content_block_stop"),
            &json!({ "type": "content_block_stop", "index": idx2 }),
        );
    }

    pub fn finish(&mut self, stop_reason: &str, usage: &StreamUsage, web_search_requests: Option<usize>) {
        self.close_block();
        let mut usage_obj = Map::new();
        usage_obj.insert("input_tokens".to_string(), json!(usage.input_tokens));
        usage_obj.insert("output_tokens".to_string(), json!(usage.output_tokens));
        if let Some(ws) = web_search_requests.filter(|&n| n > 0) {
            usage_obj.insert(
                "server_tool_use".to_string(),
                json!({ "web_search_requests": ws }),
            );
        }
        self.core.write_event(
            Some("message_delta"),
            &json!({
                "type": "message_delta",
                "delta": { "stop_reason": stop_reason, "stop_sequence": null },
                "usage": Value::Object(usage_obj)
            }),
        );
        self.core
            .write_event(Some("message_stop"), &json!({ "type": "message_stop" }));
        self.core.ended = true;
    }

    pub fn error(&mut self, message: &str) {
        self.core.write_event(
            Some("error"),
            &json!({
                "type": "error",
                "error": { "type": "api_error", "message": message }
            }),
        );
        self.core.ended = true;
    }
}

pub struct OpenAiSseState {
    pub core: SseCore,
    id: String,
    tool_index: usize,
}

impl OpenAiSseState {
    pub fn new(tx: mpsc::UnboundedSender<Bytes>, model: String) -> Self {
        Self {
            core: SseCore::new(tx, model),
            id: format!("chatcmpl-{}", Uuid::new_v4()),
            tool_index: 0,
        }
    }

    fn chunk(&mut self, delta: Value, finish_reason: Option<&str>) {
        let created = now_ms() / 1000;
        let id = self.id.clone();
        let model = self.core.model.clone();
        self.core.write_event(
            None,
            &json!({
                "id": id,
                "object": "chat.completion.chunk",
                "created": created,
                "model": model,
                "choices": [{ "index": 0, "delta": delta, "finish_reason": finish_reason }]
            }),
        );
    }

    pub fn start(&mut self) {
        self.chunk(json!({ "role": "assistant", "content": "" }), None);
    }

    pub fn text(&mut self, delta: &str) {
        if !delta.is_empty() {
            self.chunk(json!({ "content": delta }), None);
        }
    }

    pub fn thinking(&mut self, delta: &str) {
        if !delta.is_empty() {
            self.chunk(json!({ "reasoning_content": delta }), None);
        }
    }

    pub fn tool_call(&mut self, call: &StreamToolCall) {
        let idx = self.tool_index;
        self.tool_index += 1;
        let args =
            serde_json::to_string(&Value::Object(call.input.clone())).unwrap_or_else(|_| "{}".to_string());
        self.chunk(
            json!({
                "tool_calls": [{
                    "index": idx,
                    "id": call.tool_use_id,
                    "type": "function",
                    "function": { "name": call.name, "arguments": args }
                }]
            }),
            None,
        );
    }

    pub fn finish(&mut self, stop_reason: &str, usage: &StreamUsage) {
        let created = now_ms() / 1000;
        let id = self.id.clone();
        let model = self.core.model.clone();
        self.core.write_event(
            None,
            &json!({
                "id": id,
                "object": "chat.completion.chunk",
                "created": created,
                "model": model,
                "choices": [{ "index": 0, "delta": {}, "finish_reason": open_ai_finish_reason(stop_reason) }],
                "usage": {
                    "prompt_tokens": usage.input_tokens,
                    "completion_tokens": usage.output_tokens,
                    "total_tokens": usage.input_tokens + usage.output_tokens
                }
            }),
        );
        self.core.write_data_str(None, "[DONE]");
        self.core.ended = true;
    }

    pub fn error(&mut self, message: &str) {
        self.core.write_event(
            None,
            &json!({ "error": { "message": message, "type": "server_error" } }),
        );
        self.core.ended = true;
    }
}

// ============ OpenAI Responses API ============

fn responses_content(content: Option<&Value>) -> (String, Vec<KiroImage>) {
    let Some(c) = content else {
        return (String::new(), Vec::new());
    };
    if let Some(s) = c.as_str() {
        return (s.to_string(), Vec::new());
    }
    let Some(arr) = c.as_array() else {
        return (String::new(), Vec::new());
    };
    let mut texts = Vec::new();
    let mut images = Vec::new();
    for raw in arr {
        let Some(part) = as_record(Some(raw)) else {
            continue;
        };
        match part.get("type").and_then(|v| v.as_str()) {
            Some("input_text") | Some("output_text") | Some("text") => {
                let t = str_val(part.get("text"));
                if !t.is_empty() {
                    texts.push(t);
                }
            }
            Some("input_image") => {
                let url = str_val(part.get("image_url"));
                if !url.is_empty() {
                    if let Some(img) = image_from_data_url(&url) {
                        images.push(img);
                    }
                }
            }
            _ => {}
        }
    }
    (texts.join("\n"), images)
}

fn responses_output_text(output: Option<&Value>) -> (String, Vec<KiroImage>) {
    let Some(o) = output else {
        return (String::new(), Vec::new());
    };
    if let Some(s) = o.as_str() {
        return (s.to_string(), Vec::new());
    }
    if o.is_array() {
        return responses_content(Some(o));
    }
    if o.is_null() {
        (String::new(), Vec::new())
    } else {
        (serde_json::to_string(o).unwrap_or_default(), Vec::new())
    }
}

fn custom_tool_schema(tool: &Map<String, Value>) -> Map<String, Value> {
    let format = as_record(tool.get("format"));
    let hint = {
        let d = str_val(format.and_then(|f| f.get("definition")));
        if !d.is_empty() {
            d
        } else {
            str_val(format.and_then(|f| f.get("syntax")))
        }
    };
    let description = if hint.is_empty() {
        "Raw tool input".to_string()
    } else {
        format!("Raw tool input. Format:\n{}", truncate_chars(&hint, 4000))
    };

    let mut input_prop = Map::new();
    input_prop.insert("type".to_string(), json!("string"));
    input_prop.insert("description".to_string(), json!(description));

    let mut properties = Map::new();
    properties.insert("input".to_string(), Value::Object(input_prop));

    let mut schema = Map::new();
    schema.insert("type".to_string(), json!("object"));
    schema.insert("properties".to_string(), Value::Object(properties));
    schema.insert("required".to_string(), json!(["input"]));
    schema
}

fn add_responses_tool(
    raw: &Value,
    tools: &mut Vec<NormTool>,
    tool_origins: &mut HashMap<String, ToolOrigin>,
) {
    let Some(tool) = as_record(Some(raw)) else {
        return;
    };
    let name = str_val(tool.get("name"));
    if name.is_empty() || tool_origins.contains_key(&name) {
        return;
    }
    match tool.get("type").and_then(|v| v.as_str()) {
        Some("function") => {
            tools.push(NormTool {
                name: name.clone(),
                description: str_val(tool.get("description")),
                schema: as_record(tool.get("parameters")).cloned().unwrap_or_default(),
                managed: false,
            });
            tool_origins.insert(
                name.clone(),
                ToolOrigin {
                    name,
                    namespace: None,
                    custom: false,
                },
            );
        }
        Some("custom") => {
            tools.push(NormTool {
                name: name.clone(),
                description: str_val(tool.get("description")),
                schema: custom_tool_schema(tool),
                managed: false,
            });
            tool_origins.insert(
                name.clone(),
                ToolOrigin {
                    name,
                    namespace: None,
                    custom: true,
                },
            );
        }
        Some("namespace") if name == "functions" => {
            if let Some(inner_arr) = tool.get("tools").and_then(|v| v.as_array()) {
                for inner in inner_arr {
                    add_responses_tool(inner, tools, tool_origins);
                }
            }
        }
        _ => {}
    }
}

pub fn normalize_responses_request(body: &Map<String, Value>) -> NormalizedRequest {
    let mut system_texts = Vec::new();
    if let Some(inst) = body.get("instructions").and_then(|v| v.as_str()) {
        system_texts.push(inst.to_string());
    }

    let mut messages = Vec::new();
    let mut tool_origins: HashMap<String, ToolOrigin> = HashMap::new();
    let mut tools: Vec<NormTool> = Vec::new();

    if let Some(raw_tools) = body.get("tools").and_then(|v| v.as_array()) {
        for raw in raw_tools {
            add_responses_tool(raw, &mut tools, &mut tool_origins);
        }
    }
    if let Some(raw_input) = body.get("input").and_then(|v| v.as_array()) {
        for raw in raw_input {
            if let Some(item) = as_record(Some(raw)) {
                if item.get("type").and_then(|v| v.as_str()) == Some("additional_tools") {
                    if let Some(add_arr) = item.get("tools").and_then(|v| v.as_array()) {
                        for t in add_arr {
                            add_responses_tool(t, &mut tools, &mut tool_origins);
                        }
                    }
                }
            }
        }
    }

    let incoming_tool_types: Vec<String> = body
        .get("tools")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .map(|raw| {
                    let rec = as_record(Some(raw));
                    let t = rec
                        .and_then(|r| r.get("type"))
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or("?");
                    let n = rec
                        .and_then(|r| r.get("name"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    format!("{t}:{n}")
                })
                .collect()
        })
        .unwrap_or_default();

    let keys_str = body.keys().cloned().collect::<Vec<_>>().join(",");
    let tools_str = if incoming_tool_types.is_empty() {
        "(无)".to_string()
    } else {
        incoming_tool_types.join(", ")
    };
    let tool_choice_str = serde_json::to_string(body.get("tool_choice").unwrap_or(&Value::Null))
        .unwrap_or_else(|_| "null".to_string());
    let include_str = serde_json::to_string(body.get("include").unwrap_or(&Value::Null))
        .unwrap_or_else(|_| "null".to_string());
    log(
        "debug",
        &format!(
            "[Proxy] Responses body keys={keys_str} | tools={tools_str} | tool_choice={tool_choice_str} | include={include_str}"
        ),
    );

    if !tool_origins.contains_key(WEB_SEARCH_TOOL) {
        tool_origins.insert(
            WEB_SEARCH_TOOL.to_string(),
            ToolOrigin {
                name: WEB_SEARCH_TOOL.to_string(),
                namespace: None,
                custom: false,
            },
        );
    }

    let input_items: Vec<Value> = match body.get("input") {
        Some(Value::String(s)) => {
            vec![json!({ "type": "message", "role": "user", "content": s })]
        }
        Some(Value::Array(arr)) => arr.clone(),
        _ => Vec::new(),
    };

    for raw in input_items {
        let Some(item) = as_record(Some(&raw)) else {
            continue;
        };
        let item_type = {
            let t = str_val(item.get("type"));
            if t.is_empty() {
                "message".to_string()
            } else {
                t
            }
        };

        if item_type == "message" {
            let role = str_val(item.get("role"));
            let (text, images) = responses_content(item.get("content"));
            if role == "developer" || role == "system" {
                if !text.is_empty() {
                    system_texts.push(text);
                }
                continue;
            }
            let mut msg = empty_message(if role == "assistant" {
                "assistant"
            } else {
                "user"
            });
            msg.text = text;
            msg.images.extend(images);
            messages.push(msg);
            continue;
        }

        if item_type == "web_search_call" {
            let query = as_record(item.get("action"))
                .and_then(|a| a.get("query"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if !query.is_empty() {
                let mut msg = empty_message("assistant");
                msg.text = format!("[web_search] {query}");
                messages.push(msg);
            }
            continue;
        }

        if item_type == "function_call" || item_type == "custom_tool_call" {
            let mut msg = empty_message("assistant");
            let input = if item_type == "custom_tool_call" {
                let mut m = Map::new();
                m.insert("input".to_string(), json!(str_val(item.get("input"))));
                m
            } else {
                let args_str = str_val(item.get("arguments"));
                if args_str.is_empty() {
                    Map::new()
                } else {
                    serde_json::from_str::<Value>(&args_str)
                        .ok()
                        .and_then(|v| v.as_object().cloned())
                        .unwrap_or_default()
                }
            };
            msg.tool_uses.push(NormToolUse {
                tool_use_id: str_val(item.get("call_id")),
                name: str_val(item.get("name")),
                input,
            });
            messages.push(msg);
            continue;
        }

        if item_type == "function_call_output" || item_type == "custom_tool_call_output" {
            let (text, images) = responses_output_text(item.get("output"));
            let mut msg = empty_message("user");
            msg.tool_results.push(NormToolResult {
                tool_use_id: str_val(item.get("call_id")),
                content: vec![NormToolResultContent {
                    text: if text.is_empty() {
                        TOOL_IMAGE_PLACEHOLDER.to_string()
                    } else {
                        text
                    },
                }],
                status: "success".to_string(),
            });
            msg.images.extend(images);
            messages.push(msg);
            continue;
        }
    }

    let reasoning = as_record(body.get("reasoning"));
    let effort_str = reasoning
        .and_then(|r| r.get("effort"))
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .filter(|s| !s.is_empty());
    let thinking = effort_str
        .as_deref()
        .map(|e| e != "none")
        .unwrap_or(false);

    let sys_joined = system_texts
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");

    NormalizedRequest {
        model: str_val(body.get("model")),
        stream: body.get("stream").and_then(|v| v.as_bool()) == Some(true),
        system: sys_joined,
        messages,
        tools,
        max_tokens: body.get("max_output_tokens").and_then(|v| v.as_u64()),
        thinking,
        effort: effort_str,
        thinking_budget: None,
        web_search_max_uses: None,
        tools_disabled: false,
        server_search_query: None,
        server_search: false,
        tool_origins: Some(tool_origins),
        session_hint: crate::proxy::session::open_ai_session_hint(body),
    }
}

fn responses_usage(usage: &StreamUsage) -> Value {
    json!({
        "input_tokens": usage.input_tokens,
        "input_tokens_details": { "cached_tokens": 0 },
        "output_tokens": usage.output_tokens,
        "output_tokens_details": { "reasoning_tokens": 0 },
        "total_tokens": usage.input_tokens + usage.output_tokens
    })
}

fn responses_tool_item(
    call: &StreamToolCall,
    origins: Option<&HashMap<String, ToolOrigin>>,
    status: &str,
) -> Value {
    let origin = origins.and_then(|m| m.get(&call.name));
    let clean_id: String = call
        .tool_use_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    let id = format!("fc_{clean_id}");

    if origin.map(|o| o.custom).unwrap_or(false) {
        let input_str = if status != "in_progress" {
            str_val(call.input.get("input"))
        } else {
            String::new()
        };
        return json!({
            "type": "custom_tool_call",
            "id": id,
            "call_id": call.tool_use_id,
            "name": origin.map(|o| o.name.as_str()).unwrap_or(&call.name),
            "input": input_str,
            "status": status
        });
    }

    let args_str = if status != "in_progress" {
        serde_json::to_string(&Value::Object(call.input.clone())).unwrap_or_else(|_| "{}".to_string())
    } else {
        String::new()
    };
    json!({
        "type": "function_call",
        "id": id,
        "call_id": call.tool_use_id,
        "name": origin.map(|o| o.name.as_str()).unwrap_or(&call.name),
        "arguments": args_str,
        "status": status
    })
}

fn responses_error_code(message: &str, status: Option<u16>) -> &'static str {
    static QUOTA_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)monthly_request_count|reached the limit|quota").unwrap());
    static CONTEXT_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)input is too long|content_length_exceeds|context").unwrap());

    if status == Some(402) || QUOTA_RE.is_match(message) {
        return "insufficient_quota";
    }
    if CONTEXT_RE.is_match(message) {
        return "context_length_exceeded";
    }
    if status == Some(401) || status == Some(403) {
        return "invalid_api_key";
    }
    if status == Some(429) {
        return "rate_limit_exceeded";
    }
    "server_error"
}

pub struct ResponsesSseState {
    pub core: SseCore,
    response_id: String,
    created_at: i64,
    sequence: u64,
    output_index: usize,
    output: Vec<Value>,
    message: Option<(String, usize, String)>,   // (id, index, text)
    reasoning: Option<(String, usize, String)>, // (id, index, text)
    origins: Option<HashMap<String, ToolOrigin>>,
}

impl ResponsesSseState {
    pub fn new(
        tx: mpsc::UnboundedSender<Bytes>,
        model: String,
        origins: Option<HashMap<String, ToolOrigin>>,
    ) -> Self {
        Self {
            core: SseCore::new(tx, model),
            response_id: format!("resp_{}", Uuid::new_v4().simple()),
            created_at: now_ms() / 1000,
            sequence: 0,
            output_index: 0,
            output: Vec::new(),
            message: None,
            reasoning: None,
            origins,
        }
    }

    fn emit(&mut self, ev_type: &str, mut payload: Map<String, Value>) {
        let seq = self.sequence;
        self.sequence += 1;
        payload.insert("type".to_string(), json!(ev_type));
        payload.insert("sequence_number".to_string(), json!(seq));
        self.core.write_event(Some(ev_type), &Value::Object(payload));
    }

    fn snapshot(&self, status: &str, usage: Option<&StreamUsage>) -> Value {
        let mut obj = Map::new();
        obj.insert("id".to_string(), json!(self.response_id));
        obj.insert("object".to_string(), json!("response"));
        obj.insert("created_at".to_string(), json!(self.created_at));
        obj.insert("status".to_string(), json!(status));
        obj.insert("model".to_string(), json!(self.core.model));
        obj.insert(
            "output".to_string(),
            if status == "in_progress" {
                Value::Array(Vec::new())
            } else {
                Value::Array(self.output.clone())
            },
        );
        if let Some(u) = usage {
            obj.insert("usage".to_string(), responses_usage(u));
        }
        Value::Object(obj)
    }

    pub fn start(&mut self) {
        let snap1 = self.snapshot("in_progress", None);
        let mut p1 = Map::new();
        p1.insert("response".to_string(), snap1);
        self.emit("response.created", p1);

        let snap2 = self.snapshot("in_progress", None);
        let mut p2 = Map::new();
        p2.insert("response".to_string(), snap2);
        self.emit("response.in_progress", p2);
    }

    fn close_reasoning(&mut self) {
        let Some((id, index, text)) = self.reasoning.take() else {
            return;
        };
        let item = json!({
            "type": "reasoning",
            "id": id,
            "summary": [{ "type": "summary_text", "text": text }]
        });
        let mut p1 = Map::new();
        p1.insert("item_id".to_string(), json!(id));
        p1.insert("output_index".to_string(), json!(index));
        p1.insert("summary_index".to_string(), json!(0));
        p1.insert("text".to_string(), json!(text));
        self.emit("response.reasoning_summary_text.done", p1);

        let mut p2 = Map::new();
        p2.insert("output_index".to_string(), json!(index));
        p2.insert("item".to_string(), item.clone());
        self.emit("response.output_item.done", p2);

        self.output.push(item);
    }

    fn close_message(&mut self) {
        self.close_message_with_status("completed");
    }

    fn close_message_with_status(&mut self, status: &str) {
        let Some((id, index, text)) = self.message.take() else {
            return;
        };
        let part = json!({ "type": "output_text", "text": text, "annotations": [] });

        let mut p1 = Map::new();
        p1.insert("item_id".to_string(), json!(id));
        p1.insert("output_index".to_string(), json!(index));
        p1.insert("content_index".to_string(), json!(0));
        p1.insert("text".to_string(), json!(text));
        self.emit("response.output_text.done", p1);

        let mut p2 = Map::new();
        p2.insert("item_id".to_string(), json!(id));
        p2.insert("output_index".to_string(), json!(index));
        p2.insert("content_index".to_string(), json!(0));
        p2.insert("part".to_string(), part.clone());
        self.emit("response.content_part.done", p2);

        let item = json!({
            "type": "message",
            "id": id,
            "role": "assistant",
            "status": status,
            "content": [part]
        });
        let mut p3 = Map::new();
        p3.insert("output_index".to_string(), json!(index));
        p3.insert("item".to_string(), item.clone());
        self.emit("response.output_item.done", p3);

        self.output.push(item);
    }

    pub fn text(&mut self, delta: &str) {
        if delta.is_empty() {
            return;
        }
        self.close_reasoning();
        if self.message.is_none() {
            let id = format!("msg_{}", Uuid::new_v4().simple());
            let index = self.output_index;
            self.output_index += 1;
            self.message = Some((id.clone(), index, String::new()));

            let mut p1 = Map::new();
            p1.insert("output_index".to_string(), json!(index));
            p1.insert(
                "item".to_string(),
                json!({
                    "type": "message",
                    "id": id,
                    "role": "assistant",
                    "status": "in_progress",
                    "content": []
                }),
            );
            self.emit("response.output_item.added", p1);

            let mut p2 = Map::new();
            p2.insert("item_id".to_string(), json!(id));
            p2.insert("output_index".to_string(), json!(index));
            p2.insert("content_index".to_string(), json!(0));
            p2.insert(
                "part".to_string(),
                json!({ "type": "output_text", "text": "", "annotations": [] }),
            );
            self.emit("response.content_part.added", p2);
        }

        let (id, index) = {
            let m = self.message.as_mut().unwrap();
            m.2.push_str(delta);
            (m.0.clone(), m.1)
        };
        let mut p3 = Map::new();
        p3.insert("item_id".to_string(), json!(id));
        p3.insert("output_index".to_string(), json!(index));
        p3.insert("content_index".to_string(), json!(0));
        p3.insert("delta".to_string(), json!(delta));
        self.emit("response.output_text.delta", p3);
    }

    pub fn thinking(&mut self, delta: &str) {
        if delta.is_empty() {
            return;
        }
        if self.reasoning.is_none() {
            self.close_message();
            let id = format!("rs_{}", Uuid::new_v4().simple());
            let index = self.output_index;
            self.output_index += 1;
            self.reasoning = Some((id.clone(), index, String::new()));

            let mut p1 = Map::new();
            p1.insert("output_index".to_string(), json!(index));
            p1.insert(
                "item".to_string(),
                json!({ "type": "reasoning", "id": id, "summary": [] }),
            );
            self.emit("response.output_item.added", p1);

            let mut p2 = Map::new();
            p2.insert("item_id".to_string(), json!(id));
            p2.insert("output_index".to_string(), json!(index));
            p2.insert("summary_index".to_string(), json!(0));
            p2.insert(
                "part".to_string(),
                json!({ "type": "summary_text", "text": "" }),
            );
            self.emit("response.reasoning_summary_part.added", p2);
        }

        let (id, index) = {
            let r = self.reasoning.as_mut().unwrap();
            r.2.push_str(delta);
            (r.0.clone(), r.1)
        };
        let mut p3 = Map::new();
        p3.insert("item_id".to_string(), json!(id));
        p3.insert("output_index".to_string(), json!(index));
        p3.insert("summary_index".to_string(), json!(0));
        p3.insert("delta".to_string(), json!(delta));
        self.emit("response.reasoning_summary_text.delta", p3);
    }

    pub fn tool_call(&mut self, call: &StreamToolCall) {
        self.close_reasoning();
        self.close_message();
        let index = self.output_index;
        self.output_index += 1;
        let pending = responses_tool_item(call, self.origins.as_ref(), "in_progress");
        let done = responses_tool_item(call, self.origins.as_ref(), "completed");

        let mut p1 = Map::new();
        p1.insert("output_index".to_string(), json!(index));
        p1.insert("item".to_string(), pending);
        self.emit("response.output_item.added", p1);

        let item_id = done
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if done.get("type").and_then(|v| v.as_str()) == Some("function_call") {
            let arguments = done
                .get("arguments")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let mut p2 = Map::new();
            p2.insert("item_id".to_string(), json!(item_id));
            p2.insert("output_index".to_string(), json!(index));
            p2.insert("delta".to_string(), json!(arguments));
            self.emit("response.function_call_arguments.delta", p2);

            let mut p3 = Map::new();
            p3.insert("item_id".to_string(), json!(item_id));
            p3.insert("output_index".to_string(), json!(index));
            p3.insert("arguments".to_string(), json!(arguments));
            self.emit("response.function_call_arguments.done", p3);
        } else {
            let input_str = done
                .get("input")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let mut p2 = Map::new();
            p2.insert("item_id".to_string(), json!(item_id));
            p2.insert("output_index".to_string(), json!(index));
            p2.insert("delta".to_string(), json!(input_str));
            self.emit("response.custom_tool_call_input.delta", p2);

            let mut p3 = Map::new();
            p3.insert("item_id".to_string(), json!(item_id));
            p3.insert("output_index".to_string(), json!(index));
            p3.insert("input".to_string(), json!(input_str));
            self.emit("response.custom_tool_call_input.done", p3);
        }

        let mut p4 = Map::new();
        p4.insert("output_index".to_string(), json!(index));
        p4.insert("item".to_string(), done.clone());
        self.emit("response.output_item.done", p4);

        self.output.push(done);
    }

    pub fn web_search_call(&mut self, query: &str) {
        self.close_reasoning();
        self.close_message();
        let index = self.output_index;
        self.output_index += 1;
        let id = format!("ws_{}", Uuid::new_v4().simple());

        let pending = json!({
            "type": "web_search_call",
            "id": id,
            "status": "in_progress",
            "action": { "type": "search", "query": query }
        });
        let done = json!({
            "type": "web_search_call",
            "id": id,
            "status": "completed",
            "action": { "type": "search", "query": query }
        });

        let mut p1 = Map::new();
        p1.insert("output_index".to_string(), json!(index));
        p1.insert("item".to_string(), pending);
        self.emit("response.output_item.added", p1);

        let mut p2 = Map::new();
        p2.insert("output_index".to_string(), json!(index));
        p2.insert("item".to_string(), done.clone());
        self.emit("response.output_item.done", p2);

        self.output.push(done);
    }

    pub fn finish(&mut self, stop_reason: &str, usage: &StreamUsage) {
        self.close_reasoning();
        let incomplete = is_length_stop(stop_reason);
        self.close_message_with_status(if incomplete { "incomplete" } else { "completed" });
        if incomplete {
            for item in &mut self.output {
                if let Some(obj) = item.as_object_mut() {
                    if matches!(
                        obj.get("type").and_then(|v| v.as_str()),
                        Some("message" | "function_call" | "custom_tool_call")
                    ) && obj.get("status").is_some()
                    {
                        obj.insert("status".to_string(), json!("incomplete"));
                    }
                }
            }
        }
        let (status, event_name) = if incomplete {
            ("incomplete", "response.incomplete")
        } else {
            ("completed", "response.completed")
        };
        let mut snap = self.snapshot(status, Some(usage));
        if incomplete {
            if let Some(obj) = snap.as_object_mut() {
                obj.insert(
                    "incomplete_details".to_string(),
                    json!({ "reason": "max_output_tokens" }),
                );
            }
        }
        let mut p = Map::new();
        p.insert("response".to_string(), snap);
        self.emit(event_name, p);
        self.core.ended = true;
    }

    pub fn error(&mut self, message: &str, status: Option<u16>) {
        let mut snap = self.snapshot("failed", None);
        if let Some(obj) = snap.as_object_mut() {
            obj.insert(
                "error".to_string(),
                json!({
                    "code": responses_error_code(message, status),
                    "message": message
                }),
            );
        }
        let mut p = Map::new();
        p.insert("response".to_string(), snap);
        self.emit("response.failed", p);
        self.core.ended = true;
    }
}

// ============ Gemini（v1beta generateContent） ============

fn gemini_parts(value: Option<&Value>) -> Vec<&Map<String, Value>> {
    value
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|item| item.as_object()).collect())
        .unwrap_or_default()
}

pub fn normalize_gemini_request(
    body: &Map<String, Value>,
    model: &str,
    stream: bool,
) -> NormalizedRequest {
    let sys_inst = as_record(body.get("systemInstruction"))
        .or_else(|| as_record(body.get("system_instruction")));
    let system = gemini_parts(sys_inst.and_then(|s| s.get("parts")))
        .into_iter()
        .map(|p| str_val(p.get("text")))
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n");

    let mut messages = Vec::new();
    let mut pending: HashMap<String, Vec<String>> = HashMap::new();
    let mut call_seq = 0usize;

    if let Some(contents) = body.get("contents").and_then(|v| v.as_array()) {
        for raw in contents {
            let Some(content) = as_record(Some(raw)) else {
                continue;
            };
            let role = if content.get("role").and_then(|v| v.as_str()) == Some("model") {
                "assistant"
            } else {
                "user"
            };
            let mut msg = empty_message(role);
            let mut texts = Vec::new();

            for part in gemini_parts(content.get("parts")) {
                if part.get("thought").and_then(|v| v.as_bool()) == Some(true) {
                    continue;
                }
                if let Some(t) = part.get("text").and_then(|v| v.as_str()) {
                    if !t.is_empty() {
                        texts.push(t.to_string());
                    }
                    continue;
                }
                if let Some(inline) = as_record(part.get("inlineData"))
                    .or_else(|| as_record(part.get("inline_data")))
                {
                    let mime = {
                        let m = str_val(inline.get("mimeType"));
                        if m.is_empty() {
                            str_val(inline.get("mime_type"))
                        } else {
                            m
                        }
                    };
                    let data = str_val(inline.get("data"));
                    if !data.is_empty() {
                        if let Some(fmt) = mime.strip_prefix("image/") {
                            msg.images.push(KiroImage {
                                format: normalize_image_format(fmt),
                                source: KiroImageSource { bytes: data },
                            });
                        }
                    }
                    continue;
                }
                if let Some(call) = as_record(part.get("functionCall"))
                    .or_else(|| as_record(part.get("function_call")))
                {
                    let name = str_val(call.get("name"));
                    let mut id = str_val(call.get("id"));
                    if id.is_empty() {
                        call_seq += 1;
                        id = format!("call_{call_seq}_{name}");
                    }
                    pending.entry(name.clone()).or_default().push(id.clone());
                    msg.tool_uses.push(NormToolUse {
                        tool_use_id: id,
                        name,
                        input: as_record(call.get("args")).cloned().unwrap_or_default(),
                    });
                    continue;
                }
                if let Some(response) = as_record(part.get("functionResponse"))
                    .or_else(|| as_record(part.get("function_response")))
                {
                    let name = str_val(response.get("name"));
                    let mut id = str_val(response.get("id"));
                    if id.is_empty() {
                        id = pending
                            .get_mut(&name)
                            .and_then(|q| {
                                if q.is_empty() {
                                    None
                                } else {
                                    Some(q.remove(0))
                                }
                            })
                            .unwrap_or_else(|| {
                                call_seq += 1;
                                format!("call_{call_seq}_{name}")
                            });
                    }
                    let payload = response.get("response");
                    let text = match payload {
                        Some(Value::String(s)) => s.clone(),
                        Some(v) if !v.is_null() => serde_json::to_string(v).unwrap_or_default(),
                        _ => "{}".to_string(),
                    };
                    msg.tool_results.push(NormToolResult {
                        tool_use_id: id,
                        content: vec![NormToolResultContent { text }],
                        status: "success".to_string(),
                    });
                }
            }

            msg.text = texts.join("\n");
            messages.push(msg);
        }
    }

    let mut tools = Vec::new();
    if let Some(raw_tools) = body.get("tools").and_then(|v| v.as_array()) {
        for raw_tool in raw_tools {
            let Some(tool) = as_record(Some(raw_tool)) else {
                continue;
            };
            let decls = tool
                .get("functionDeclarations")
                .or_else(|| tool.get("function_declarations"));
            for decl in gemini_parts(decls) {
                let name = str_val(decl.get("name"));
                if name.is_empty() {
                    continue;
                }
                let schema = as_record(decl.get("parameters"))
                    .or_else(|| as_record(decl.get("parametersJsonSchema")))
                    .cloned()
                    .unwrap_or_default();
                tools.push(NormTool {
                    name,
                    description: str_val(decl.get("description")),
                    schema,
                    managed: false,
                });
            }
        }
    }

    let generation = as_record(body.get("generationConfig"))
        .or_else(|| as_record(body.get("generation_config")));
    let thinking_config = generation.and_then(|g| {
        as_record(g.get("thinkingConfig")).or_else(|| as_record(g.get("thinking_config")))
    });
    let budget = thinking_config
        .and_then(|tc| tc.get("thinkingBudget"))
        .and_then(|v| v.as_u64());
    let level = thinking_config
        .map(|tc| str_val(tc.get("thinkingLevel")).to_lowercase())
        .unwrap_or_default();
    let include_thoughts = thinking_config
        .and_then(|tc| tc.get("includeThoughts"))
        .and_then(|v| v.as_bool())
        == Some(true);

    let thinking = include_thoughts || budget.map(|b| b > 0).unwrap_or(false) || !level.is_empty();

    NormalizedRequest {
        model: model.to_string(),
        stream,
        system,
        messages,
        tools,
        max_tokens: generation
            .and_then(|g| g.get("maxOutputTokens"))
            .and_then(|v| v.as_u64()),
        thinking,
        effort: if level.is_empty() { None } else { Some(level) },
        thinking_budget: budget.filter(|&b| b > 0),
        web_search_max_uses: None,
        tools_disabled: false,
        server_search_query: None,
        server_search: false,
        tool_origins: None,
        session_hint: None,
    }
}

fn gemini_finish_reason(stop_reason: &str) -> &'static str {
    if stop_reason == "max_tokens" {
        "MAX_TOKENS"
    } else {
        "STOP"
    }
}

fn gemini_usage(usage: &StreamUsage) -> Value {
    json!({
        "promptTokenCount": usage.input_tokens,
        "candidatesTokenCount": usage.output_tokens,
        "totalTokenCount": usage.input_tokens + usage.output_tokens
    })
}

fn gemini_call_part(call: &StreamToolCall) -> Value {
    json!({
        "functionCall": {
            "id": call.tool_use_id,
            "name": call.name,
            "args": Value::Object(call.input.clone())
        }
    })
}

pub struct GeminiSseState {
    pub core: SseCore,
}

impl GeminiSseState {
    pub fn new(tx: mpsc::UnboundedSender<Bytes>, model: String) -> Self {
        Self {
            core: SseCore::new(tx, model),
        }
    }

    fn candidate(&mut self, parts: Vec<Value>) {
        let model = self.core.model.clone();
        self.core.write_event(
            None,
            &json!({
                "candidates": [{ "content": { "role": "model", "parts": parts }, "index": 0 }],
                "modelVersion": model
            }),
        );
    }

    pub fn start(&mut self) {
        self.core.started = true;
        self.core.last_write_at = now_ms();
    }

    pub fn text(&mut self, delta: &str) {
        if !delta.is_empty() {
            self.candidate(vec![json!({ "text": delta })]);
        }
    }

    pub fn thinking(&mut self, delta: &str) {
        if !delta.is_empty() {
            self.candidate(vec![json!({ "text": delta, "thought": true })]);
        }
    }

    pub fn tool_call(&mut self, call: &StreamToolCall) {
        self.candidate(vec![gemini_call_part(call)]);
    }

    pub fn finish(&mut self, stop_reason: &str, usage: &StreamUsage) {
        let model = self.core.model.clone();
        self.core.write_event(
            None,
            &json!({
                "candidates": [{
                    "content": { "role": "model", "parts": [{ "text": "" }] },
                    "finishReason": gemini_finish_reason(stop_reason),
                    "index": 0
                }],
                "usageMetadata": gemini_usage(usage),
                "modelVersion": model
            }),
        );
        self.core.ended = true;
    }

    pub fn error(&mut self, message: &str) {
        self.core.write_event(
            None,
            &json!({ "error": { "code": 500, "message": message, "status": "INTERNAL" } }),
        );
        self.core.ended = true;
    }
}

// ============ 统一 SSE Writer 枚举 ============

pub enum SseWriter {
    Anthropic(AnthropicSseState),
    OpenAi(OpenAiSseState),
    Responses(ResponsesSseState),
    Gemini(GeminiSseState),
}

impl SseWriter {
    pub fn flushed(&self) -> bool {
        self.core().started
    }

    fn core(&self) -> &SseCore {
        match self {
            SseWriter::Anthropic(w) => &w.core,
            SseWriter::OpenAi(w) => &w.core,
            SseWriter::Responses(w) => &w.core,
            SseWriter::Gemini(w) => &w.core,
        }
    }

    fn core_mut(&mut self) -> &mut SseCore {
        match self {
            SseWriter::Anthropic(w) => &mut w.core,
            SseWriter::OpenAi(w) => &mut w.core,
            SseWriter::Responses(w) => &mut w.core,
            SseWriter::Gemini(w) => &mut w.core,
        }
    }

    pub fn start(&mut self, input_tokens: u64) {
        match self {
            SseWriter::Anthropic(w) => w.start(input_tokens),
            SseWriter::OpenAi(w) => w.start(),
            SseWriter::Responses(w) => w.start(),
            SseWriter::Gemini(w) => w.start(),
        }
    }

    pub fn text(&mut self, delta: &str) {
        match self {
            SseWriter::Anthropic(w) => w.text(delta),
            SseWriter::OpenAi(w) => w.text(delta),
            SseWriter::Responses(w) => w.text(delta),
            SseWriter::Gemini(w) => w.text(delta),
        }
    }

    pub fn thinking(&mut self, delta: &str) {
        match self {
            SseWriter::Anthropic(w) => w.thinking(delta),
            SseWriter::OpenAi(w) => w.thinking(delta),
            SseWriter::Responses(w) => w.thinking(delta),
            SseWriter::Gemini(w) => w.thinking(delta),
        }
    }

    pub fn tool_call(&mut self, call: &StreamToolCall) {
        match self {
            SseWriter::Anthropic(w) => w.tool_call(call),
            SseWriter::OpenAi(w) => w.tool_call(call),
            SseWriter::Responses(w) => w.tool_call(call),
            SseWriter::Gemini(w) => w.tool_call(call),
        }
    }

    pub fn finish(&mut self, stop_reason: &str, usage: &StreamUsage, web_search_requests: Option<usize>) {
        match self {
            SseWriter::Anthropic(w) => w.finish(stop_reason, usage, web_search_requests),
            SseWriter::OpenAi(w) => w.finish(stop_reason, usage),
            SseWriter::Responses(w) => w.finish(stop_reason, usage),
            SseWriter::Gemini(w) => w.finish(stop_reason, usage),
        }
    }

    pub fn error(&mut self, message: &str, status: Option<u16>) {
        match self {
            SseWriter::Anthropic(w) => w.error(message),
            SseWriter::OpenAi(w) => w.error(message),
            SseWriter::Responses(w) => w.error(message, status),
            SseWriter::Gemini(w) => w.error(message),
        }
    }

    pub fn heartbeat(&mut self, idle_ms: i64) {
        let is_anthropic = matches!(self, SseWriter::Anthropic(_));
        let core = self.core_mut();
        if !core.started || core.ended || now_ms() - core.last_write_at < idle_ms {
            return;
        }
        let frame = if is_anthropic {
            "event: ping\ndata: {\"type\":\"ping\"}\n\n"
        } else {
            ": ping\n\n"
        };
        core.write_raw(frame);
    }
}

// ============ 非流式响应 ============

#[derive(Debug, Clone)]
pub struct CollectedResult {
    pub search_blocks: Vec<ServerSearchBlock>,
    pub text: String,
    pub thinking: String,
    pub tool_calls: Vec<StreamToolCall>,
    pub stop_reason: String,
    pub usage: StreamUsage,
}

pub fn build_anthropic_response(model: &str, result: &CollectedResult) -> Value {
    let mut content: Vec<Value> = Vec::new();
    if !result.thinking.is_empty() {
        content.push(json!({ "type": "thinking", "thinking": result.thinking }));
    }
    for block in &result.search_blocks {
        content.push(json!({
            "type": "server_tool_use",
            "id": block.id,
            "name": "web_search",
            "input": { "query": block.query }
        }));
        content.push(json!({
            "type": "web_search_tool_result",
            "tool_use_id": block.id,
            "content": block.results
        }));
    }
    if !result.text.is_empty() {
        content.push(json!({ "type": "text", "text": result.text }));
    }
    for call in &result.tool_calls {
        content.push(json!({
            "type": "tool_use",
            "id": call.tool_use_id,
            "name": call.name,
            "input": Value::Object(call.input.clone())
        }));
    }
    if content.is_empty() {
        content.push(json!({ "type": "text", "text": "" }));
    }

    let mut usage_obj = Map::new();
    usage_obj.insert("input_tokens".to_string(), json!(result.usage.input_tokens));
    usage_obj.insert("output_tokens".to_string(), json!(result.usage.output_tokens));
    if !result.search_blocks.is_empty() {
        usage_obj.insert(
            "server_tool_use".to_string(),
            json!({ "web_search_requests": result.search_blocks.len() }),
        );
    }

    json!({
        "id": format!("msg_{}", Uuid::new_v4().simple()),
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": content,
        "stop_reason": result.stop_reason,
        "stop_sequence": null,
        "usage": Value::Object(usage_obj)
    })
}

pub fn build_open_ai_response(model: &str, result: &CollectedResult) -> Value {
    let mut message = Map::new();
    message.insert("role".to_string(), json!("assistant"));
    if result.tool_calls.is_empty() {
        message.insert("content".to_string(), json!(result.text));
    } else {
        message.insert("content".to_string(), Value::Null);
    }
    if !result.thinking.is_empty() {
        message.insert("reasoning_content".to_string(), json!(result.thinking));
    }
    if !result.tool_calls.is_empty() {
        let tc: Vec<Value> = result
            .tool_calls
            .iter()
            .map(|call| {
                let args = serde_json::to_string(&Value::Object(call.input.clone()))
                    .unwrap_or_else(|_| "{}".to_string());
                json!({
                    "id": call.tool_use_id,
                    "type": "function",
                    "function": { "name": call.name, "arguments": args }
                })
            })
            .collect();
        message.insert("tool_calls".to_string(), Value::Array(tc));
    }

    json!({
        "id": format!("chatcmpl-{}", Uuid::new_v4()),
        "object": "chat.completion",
        "created": now_ms() / 1000,
        "model": model,
        "choices": [{
            "index": 0,
            "message": Value::Object(message),
            "finish_reason": open_ai_finish_reason(&result.stop_reason)
        }],
        "usage": {
            "prompt_tokens": result.usage.input_tokens,
            "completion_tokens": result.usage.output_tokens,
            "total_tokens": result.usage.input_tokens + result.usage.output_tokens
        }
    })
}

fn is_length_stop(stop_reason: &str) -> bool {
    matches!(stop_reason, "max_tokens" | "length" | "max_output_tokens")
}

pub fn build_responses_response(
    model: &str,
    result: &CollectedResult,
    origins: Option<&HashMap<String, ToolOrigin>>,
) -> Value {
    let incomplete = is_length_stop(&result.stop_reason);
    let item_status = if incomplete {
        "incomplete"
    } else {
        "completed"
    };

    let mut output: Vec<Value> = Vec::new();
    if !result.thinking.is_empty() {
        output.push(json!({
            "type": "reasoning",
            "id": format!("rs_{}", Uuid::new_v4().simple()),
            "summary": [{ "type": "summary_text", "text": result.thinking }]
        }));
    }
    if !result.text.is_empty() {
        output.push(json!({
            "type": "message",
            "id": format!("msg_{}", Uuid::new_v4().simple()),
            "role": "assistant",
            "status": item_status,
            "content": [{ "type": "output_text", "text": result.text, "annotations": [] }]
        }));
    }
    for call in &result.tool_calls {
        output.push(responses_tool_item(call, origins, item_status));
    }

    let mut resp = json!({
        "id": format!("resp_{}", Uuid::new_v4().simple()),
        "object": "response",
        "created_at": now_ms() / 1000,
        "status": item_status,
        "model": model,
        "output": output,
        "output_text": result.text,
        "usage": responses_usage(&result.usage)
    });
    if incomplete {
        if let Some(obj) = resp.as_object_mut() {
            obj.insert(
                "incomplete_details".to_string(),
                json!({ "reason": "max_output_tokens" }),
            );
        }
    }
    resp
}

pub fn build_gemini_response(model: &str, result: &CollectedResult) -> Value {
    let mut parts: Vec<Value> = Vec::new();
    if !result.thinking.is_empty() {
        parts.push(json!({ "text": result.thinking, "thought": true }));
    }
    if !result.text.is_empty() {
        parts.push(json!({ "text": result.text }));
    }
    for call in &result.tool_calls {
        parts.push(gemini_call_part(call));
    }
    if parts.is_empty() {
        parts.push(json!({ "text": "" }));
    }

    json!({
        "candidates": [{
            "content": { "role": "model", "parts": parts },
            "finishReason": gemini_finish_reason(&result.stop_reason),
            "index": 0
        }],
        "usageMetadata": gemini_usage(&result.usage),
        "modelVersion": model
    })
}
