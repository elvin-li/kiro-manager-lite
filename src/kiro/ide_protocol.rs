// Kiro Runtime (AWS JSON 1.0) <-> Anthropic / OpenAI / Responses streaming APIs.
// Only message data crosses the boundary; IDE headers, account IDs, and profileArn stay out.
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use uuid::Uuid;

/// Standard IEEE 802.3 CRC32 (matches Node `zlib.crc32` used by AWS event-stream).
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xffff_ffff;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xedb8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

/// Encode an AWS event-stream binary frame with prelude CRC32 and message CRC32.
/// Header string values use type code 7.
pub fn ide_frame(event: &str, data: &Value, exception: bool) -> Vec<u8> {
    let fields: [(&str, &str); 3] = [
        (
            if exception {
                ":exception-type"
            } else {
                ":event-type"
            },
            event,
        ),
        (
            ":content-type",
            if event == "initial-response" {
                "application/x-amz-json-1.0"
            } else {
                "application/json"
            },
        ),
        (
            ":message-type",
            if exception { "exception" } else { "event" },
        ),
    ];

    let mut headers = Vec::new();
    for (k, v) in fields {
        let kb = k.as_bytes();
        let vb = v.as_bytes();
        headers.push(kb.len() as u8);
        headers.extend_from_slice(kb);
        headers.push(7); // string type
        headers.extend_from_slice(&(vb.len() as u16).to_be_bytes());
        headers.extend_from_slice(vb);
    }

    let payload = serde_json::to_vec(data).unwrap_or_else(|_| b"{}".to_vec());
    let total_len = 16 + headers.len() + payload.len();
    let mut frame = Vec::with_capacity(total_len);
    frame.extend_from_slice(&(total_len as u32).to_be_bytes());
    frame.extend_from_slice(&(headers.len() as u32).to_be_bytes());
    let prelude_crc = crc32(&frame[0..8]);
    frame.extend_from_slice(&prelude_crc.to_be_bytes());
    frame.extend_from_slice(&headers);
    frame.extend_from_slice(&payload);
    let msg_crc = crc32(&frame);
    frame.extend_from_slice(&msg_crc.to_be_bytes());
    frame
}

pub fn convert_ide_request(
    body: &Value,
    protocol: &str,
    model: &str,
    max_tokens: u64,
    local: bool,
    efforts: Option<&[String]>,
) -> Result<Value, String> {
    let state = body
        .get("conversationState")
        .and_then(|v| v.as_object())
        .ok_or_else(|| "Missing conversationState".to_string())?;
    let current_turn = state
        .get("currentMessage")
        .and_then(|v| v.as_object())
        .ok_or_else(|| "Missing currentMessage".to_string())?;
    let current_user = current_turn
        .get("userInputMessage")
        .and_then(|v| v.as_object())
        .ok_or_else(|| "Missing currentMessage.userInputMessage".to_string())?;

    let anthropic = protocol == "anthropic";
    let responses = protocol == "responses";

    let mut tools: Vec<Value> = Vec::new();
    if let Some(raw_tools) = current_user
        .get("userInputMessageContext")
        .and_then(|v| v.get("tools"))
        .and_then(|v| v.as_array())
    {
        for item in raw_tools {
            let Some(spec) = item.get("toolSpecification").and_then(|v| v.as_object()) else {
                continue;
            };
            let Some(name) = spec.get("name").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) else {
                continue;
            };
            let description = spec
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let parameters = spec
                .get("inputSchema")
                .and_then(|v| v.get("json"))
                .cloned()
                .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
            if anthropic {
                tools.push(json!({
                    "name": name,
                    "description": description,
                    "input_schema": parameters,
                }));
            } else if responses {
                tools.push(json!({
                    "type": "function",
                    "name": name,
                    "description": description,
                    "parameters": parameters,
                }));
            } else {
                tools.push(json!({
                    "type": "function",
                    "function": {
                        "name": name,
                        "description": description,
                        "parameters": parameters,
                    }
                }));
            }
        }
    }

    let mut messages: Vec<Value> = Vec::new();
    let history = state
        .get("history")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let all_turns = history
        .into_iter()
        .chain(std::iter::once(Value::Object(current_turn.clone())));

    for turn in all_turns {
        if let Some(assistant) = turn.get("assistantResponseMessage").and_then(|v| v.as_object()) {
            let text = assistant
                .get("content")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let uses = assistant
                .get("toolUses")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            if anthropic {
                let mut content = Vec::new();
                if !text.is_empty() {
                    content.push(json!({ "type": "text", "text": text }));
                }
                for u in uses {
                    let id = u.get("toolUseId").and_then(|v| v.as_str()).unwrap_or("");
                    let name = u.get("name").and_then(|v| v.as_str()).unwrap_or("");
                    let input = u.get("input").cloned().unwrap_or_else(|| json!({}));
                    content.push(json!({
                        "type": "tool_use",
                        "id": id,
                        "name": name,
                        "input": input,
                    }));
                }
                if !content.is_empty() {
                    messages.push(json!({ "role": "assistant", "content": content }));
                }
            } else if responses {
                if !text.is_empty() {
                    messages.push(json!({ "role": "assistant", "content": text }));
                }
                for u in uses {
                    let id = u.get("toolUseId").and_then(|v| v.as_str()).unwrap_or("");
                    let name = u.get("name").and_then(|v| v.as_str()).unwrap_or("");
                    let input = u.get("input").cloned().unwrap_or_else(|| json!({}));
                    let args = serde_json::to_string(&input).unwrap_or_else(|_| "{}".to_string());
                    messages.push(json!({
                        "type": "function_call",
                        "call_id": id,
                        "name": name,
                        "arguments": args,
                    }));
                }
            } else if !uses.is_empty() {
                let tool_calls: Vec<Value> = uses
                    .into_iter()
                    .map(|u| {
                        let id = u.get("toolUseId").and_then(|v| v.as_str()).unwrap_or("");
                        let name = u.get("name").and_then(|v| v.as_str()).unwrap_or("");
                        let input = u.get("input").cloned().unwrap_or_else(|| json!({}));
                        let args =
                            serde_json::to_string(&input).unwrap_or_else(|_| "{}".to_string());
                        json!({
                            "type": "function",
                            "id": id,
                            "function": { "name": name, "arguments": args }
                        })
                    })
                    .collect();
                let content_val = if text.is_empty() {
                    Value::Null
                } else {
                    Value::String(text.to_string())
                };
                messages.push(json!({
                    "role": "assistant",
                    "content": content_val,
                    "tool_calls": tool_calls,
                }));
            } else if !text.is_empty() {
                messages.push(json!({ "role": "assistant", "content": text }));
            }
            continue;
        }

        let Some(user) = turn.get("userInputMessage").and_then(|v| v.as_object()) else {
            continue;
        };
        let mut content: Vec<Value> = Vec::new();
        if let Some(results) = user
            .get("userInputMessageContext")
            .and_then(|v| v.get("toolResults"))
            .and_then(|v| v.as_array())
        {
            for result in results {
                let id = result
                    .get("toolUseId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let output = result
                    .get("content")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .map(|part| {
                                if let Some(t) = part.get("text").and_then(|v| v.as_str()) {
                                    t.to_string()
                                } else {
                                    serde_json::to_string(part).unwrap_or_default()
                                }
                            })
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default();
                if anthropic {
                    let is_err = result.get("status").and_then(|v| v.as_str()) == Some("error");
                    content.push(json!({
                        "type": "tool_result",
                        "tool_use_id": id,
                        "content": output,
                        "is_error": is_err,
                    }));
                } else if responses {
                    messages.push(json!({
                        "type": "function_call_output",
                        "call_id": id,
                        "output": output,
                    }));
                } else {
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": id,
                        "content": output,
                    }));
                }
            }
        }
        if let Some(text) = user.get("content").and_then(|v| v.as_str()) {
            if !text.is_empty() {
                content.push(json!({
                    "type": if responses { "input_text" } else { "text" },
                    "text": text,
                }));
            }
        }
        if let Some(images) = user.get("images").and_then(|v| v.as_array()) {
            for img in images {
                let Some(data) = img
                    .get("source")
                    .and_then(|s| s.get("bytes"))
                    .and_then(|v| v.as_str())
                else {
                    continue;
                };
                let fmt = img.get("format").and_then(|v| v.as_str()).unwrap_or("png");
                let mime = format!("image/{}", if fmt == "jpg" { "jpeg" } else { fmt });
                let data_url = format!("data:{mime};base64,{data}");
                if anthropic {
                    content.push(json!({
                        "type": "image",
                        "source": {
                            "type": "base64",
                            "media_type": mime,
                            "data": data,
                        }
                    }));
                } else if responses {
                    content.push(json!({
                        "type": "input_image",
                        "image_url": data_url,
                    }));
                } else {
                    content.push(json!({
                        "type": "image_url",
                        "image_url": { "url": data_url },
                    }));
                }
            }
        }
        if !content.is_empty() {
            messages.push(json!({ "role": "user", "content": content }));
        }
    }

    if messages.is_empty() {
        return Err("Empty Kiro conversation".to_string());
    }

    let mut req = Map::new();
    req.insert("model".to_string(), Value::String(model.to_string()));
    req.insert("stream".to_string(), Value::Bool(true));
    req.insert(
        if responses { "input" } else { "messages" }.to_string(),
        Value::Array(messages),
    );
    if !tools.is_empty() {
        req.insert("tools".to_string(), Value::Array(tools));
    }
    if anthropic {
        req.insert(
            "max_tokens".to_string(),
            json!(if max_tokens > 0 { max_tokens } else { 8192 }),
        );
    }
    if responses {
        req.insert("store".to_string(), Value::Bool(false));
    }
    if protocol == "openai" {
        req.insert(
            "stream_options".to_string(),
            json!({ "include_usage": true }),
        );
    }

    let fields = body.get("additionalModelRequestFields");
    let effort = fields
        .and_then(|f| f.get("output_config"))
        .and_then(|o| o.get("effort"))
        .and_then(|v| v.as_str())
        .or_else(|| {
            fields
                .and_then(|f| f.get("reasoning"))
                .and_then(|r| r.get("effort"))
                .and_then(|v| v.as_str())
        });

    if !local {
        if let (Some(eff), Some(allowed)) = (effort, efforts) {
            if allowed.iter().any(|x| x == eff) {
                if anthropic {
                    req.insert("output_config".to_string(), json!({ "effort": eff }));
                } else if responses {
                    req.insert("reasoning".to_string(), json!({ "effort": eff }));
                } else {
                    req.insert("reasoning_effort".to_string(), json!(eff));
                }
            }
        }
    } else {
        if let Some(eff) = effort {
            req.insert("output_config".to_string(), json!({ "effort": eff }));
        }
        req.insert("thinking".to_string(), json!({ "type": "adaptive" }));
        if let Some(conv_id) = state.get("conversationId").and_then(|v| v.as_str()) {
            if !conv_id.is_empty() {
                let user_id = json!({ "session_id": conv_id }).to_string();
                req.insert("metadata".to_string(), json!({ "user_id": user_id }));
            }
        }
    }

    Ok(Value::Object(req))
}

#[derive(Default)]
struct ToolAccum {
    id: String,
    name: String,
    args: String,
}

/// Incremental SSE -> AWS event-stream converter.
pub struct IdeStreamConverter {
    protocol: String,
    context_window: u64,
    pending: String,
    calls: BTreeMap<usize, ToolAccum>,
    stop: String,
    complete: bool,
    input: u64,
    cache_read: u64,
    cache_write: u64,
    output: u64,
    emitted: bool,
}

const MAX_PENDING_BYTES: usize = 16 * 1024 * 1024;
const MAX_TOOL_ARGS_BYTES: usize = 16 * 1024 * 1024;

impl IdeStreamConverter {
    pub fn new(protocol: &str, context_window: u64) -> Self {
        Self {
            protocol: protocol.to_string(),
            context_window,
            pending: String::new(),
            calls: BTreeMap::new(),
            stop: String::new(),
            complete: false,
            input: 0,
            cache_read: 0,
            cache_write: 0,
            output: 0,
            emitted: false,
        }
    }

    fn append_tool(&mut self, index: usize, id: Option<&str>, name: Option<&str>, args: Option<&str>) -> Result<(), String> {
        let entry = self.calls.entry(index).or_default();
        if let Some(v) = id {
            if !v.is_empty() {
                entry.id = v.to_string();
            }
        }
        if let Some(v) = name {
            if !v.is_empty() {
                entry.name = v.to_string();
            }
        }
        if let Some(v) = args {
            entry.args.push_str(v);
            if entry.args.len() > MAX_TOOL_ARGS_BYTES {
                return Err("Oversized tool input".to_string());
            }
        }
        Ok(())
    }

    pub fn push_chunk(&mut self, chunk: &[u8]) -> Result<Vec<Vec<u8>>, String> {
        let text = String::from_utf8_lossy(chunk);
        self.pending.push_str(&text);
        let mut frames = Vec::new();
        loop {
            let split_pos = find_sse_boundary(&self.pending);
            let Some((end, sep_len)) = split_pos else {
                break;
            };
            let record = self.pending[..end].to_string();
            self.pending.drain(..end + sep_len);
            if let Some(data) = extract_sse_data(&record) {
                self.handle_data(&data, &mut frames)?;
            }
        }
        if self.pending.len() > MAX_PENDING_BYTES {
            return Err("Oversized SSE record".to_string());
        }
        Ok(frames)
    }

    pub fn finish(&mut self) -> Result<Vec<Vec<u8>>, String> {
        let mut frames = Vec::new();
        let tail = std::mem::take(&mut self.pending);
        let trimmed = tail.trim();
        if let Some(data) = extract_sse_data(trimmed) {
            self.handle_data(&data, &mut frames)?;
        }

        if self.stop == "content_filter" || self.stop == "refusal" {
            return Err("Generation blocked".to_string());
        }
        if !self.complete || (!self.emitted && self.calls.is_empty()) {
            return Err("Incomplete upstream stream".to_string());
        }

        let limited = matches!(
            self.stop.as_str(),
            "length" | "max_tokens" | "max_output_tokens"
        );
        if !limited {
            for tool in self.calls.values() {
                let raw_args = if tool.args.is_empty() {
                    "{}"
                } else {
                    tool.args.as_str()
                };
                let parsed: Value = serde_json::from_str(raw_args)
                    .map_err(|_| "Invalid tool call".to_string())?;
                if tool.name.is_empty() || !parsed.is_object() {
                    return Err("Invalid tool call".to_string());
                }
            }
            for tool in self.calls.values() {
                let tool_use_id = if tool.id.is_empty() {
                    Uuid::new_v4().to_string()
                } else {
                    tool.id.clone()
                };
                let input_str = if tool.args.is_empty() {
                    "{}"
                } else {
                    tool.args.as_str()
                };
                frames.push(ide_frame(
                    "toolUseEvent",
                    &json!({
                        "toolUseId": tool_use_id,
                        "name": tool.name,
                        "input": input_str,
                        "stop": false,
                    }),
                    false,
                ));
                frames.push(ide_frame(
                    "toolUseEvent",
                    &json!({
                        "toolUseId": tool_use_id,
                        "name": tool.name,
                        "stop": true,
                    }),
                    false,
                ));
            }
        }

        let stop_reason = if limited {
            "MAX_TOKENS"
        } else if !self.calls.is_empty() {
            "TOOL_USE"
        } else {
            "END_TURN"
        };
        let mut meta = Map::new();
        meta.insert("stopReason".to_string(), json!(stop_reason));
        if self.input > 0 || self.output > 0 {
            let uncached = self
                .input
                .saturating_sub(self.cache_read)
                .saturating_sub(self.cache_write);
            meta.insert(
                "tokenUsage".to_string(),
                json!({
                    "uncachedInputTokens": uncached,
                    "outputTokens": self.output,
                    "cacheReadInputTokens": self.cache_read,
                    "cacheWriteInputTokens": self.cache_write,
                    "totalTokens": self.input.saturating_add(self.output),
                }),
            );
        }
        frames.push(ide_frame("metadataEvent", &Value::Object(meta), false));

        if self.input > 0 && self.context_window > 0 {
            let pct = ((self.input as f64) * 100.0 / (self.context_window as f64)).min(100.0);
            frames.push(ide_frame(
                "contextUsageEvent",
                &json!({ "contextUsagePercentage": pct }),
                false,
            ));
        }
        Ok(frames)
    }

    fn handle_data(&mut self, line: &str, frames: &mut Vec<Vec<u8>>) -> Result<(), String> {
        if line == "[DONE]" {
            self.complete = true;
            return Ok(());
        }
        let e: Value = serde_json::from_str(line).map_err(|_| "Invalid SSE JSON".to_string())?;
        let typ = e.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if e.get("error").is_some_and(|v| !v.is_null())
            || typ == "error"
            || typ == "response.failed"
        {
            return Err("Upstream stream failed".to_string());
        }

        let usage = e
            .get("usage")
            .or_else(|| e.get("message").and_then(|m| m.get("usage")))
            .or_else(|| e.get("response").and_then(|r| r.get("usage")));
        if let Some(u) = usage.and_then(|v| v.as_object()) {
            let input_opt = u
                .get("input_tokens")
                .and_then(|v| v.as_u64())
                .or_else(|| u.get("prompt_tokens").and_then(|v| v.as_u64()));
            if let Some(inp) = input_opt {
                self.cache_read = u
                    .get("cache_read_input_tokens")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                self.cache_write = u
                    .get("cache_creation_input_tokens")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                self.input = inp
                    .saturating_add(self.cache_read)
                    .saturating_add(self.cache_write);
            }
            if let Some(out) = u
                .get("output_tokens")
                .and_then(|v| v.as_u64())
                .or_else(|| u.get("completion_tokens").and_then(|v| v.as_u64()))
            {
                self.output = out;
            }
        }

        let mut text: Option<String> = None;
        let mut thought: Option<String> = None;

        if self.protocol == "anthropic" {
            let index = e.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            if let Some(block) = e.get("content_block").and_then(|v| v.as_object()) {
                match block.get("type").and_then(|v| v.as_str()) {
                    Some("tool_use") => {
                        let init_args = block
                            .get("input")
                            .and_then(|v| v.as_object())
                            .filter(|m| !m.is_empty())
                            .and_then(|m| serde_json::to_string(m).ok());
                        self.append_tool(
                            index,
                            block.get("id").and_then(|v| v.as_str()),
                            block.get("name").and_then(|v| v.as_str()),
                            init_args.as_deref(),
                        )?;
                    }
                    Some("text") => {
                        text = block.get("text").and_then(|v| v.as_str()).map(str::to_string);
                    }
                    _ => {}
                }
            }
            if let Some(delta) = e.get("delta").and_then(|v| v.as_object()) {
                if let Some(t) = delta.get("text").and_then(|v| v.as_str()) {
                    text = Some(t.to_string());
                }
                if let Some(th) = delta.get("thinking").and_then(|v| v.as_str()) {
                    thought = Some(th.to_string());
                }
                if let Some(pj) = delta.get("partial_json").and_then(|v| v.as_str()) {
                    self.append_tool(index, None, None, Some(pj))?;
                }
                if let Some(sr) = delta.get("stop_reason").and_then(|v| v.as_str()) {
                    if !sr.is_empty() {
                        self.stop = sr.to_string();
                    }
                }
            }
            if typ == "message_stop" {
                self.complete = true;
            }
        } else if self.protocol == "openai" {
            if let Some(choice) = e
                .get("choices")
                .and_then(|v| v.as_array())
                .and_then(|a| a.first())
            {
                if let Some(delta) = choice.get("delta").and_then(|v| v.as_object()) {
                    if let Some(t) = delta.get("content").and_then(|v| v.as_str()) {
                        text = Some(t.to_string());
                    }
                    if let Some(th) = delta.get("reasoning_content").and_then(|v| v.as_str()) {
                        thought = Some(th.to_string());
                    }
                    if let Some(tcs) = delta.get("tool_calls").and_then(|v| v.as_array()) {
                        for tc in tcs {
                            let idx = tc.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                            let id = tc.get("id").and_then(|v| v.as_str());
                            let name = tc
                                .get("function")
                                .and_then(|f| f.get("name"))
                                .and_then(|v| v.as_str());
                            let args = tc
                                .get("function")
                                .and_then(|f| f.get("arguments"))
                                .and_then(|v| v.as_str());
                            self.append_tool(idx, id, name, args)?;
                        }
                    }
                }
                if let Some(fr) = choice.get("finish_reason").and_then(|v| v.as_str()) {
                    if !fr.is_empty() {
                        self.stop = fr.to_string();
                        self.complete = true;
                    }
                }
            }
        } else {
            let idx = e
                .get("output_index")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize;
            if typ == "response.output_text.delta" {
                if let Some(d) = e.get("delta").and_then(|v| v.as_str()) {
                    text = Some(d.to_string());
                }
            }
            if typ == "response.reasoning_summary_text.delta" {
                if let Some(d) = e.get("delta").and_then(|v| v.as_str()) {
                    thought = Some(d.to_string());
                }
            }
            if let Some(item) = e.get("item").and_then(|v| v.as_object()) {
                if item.get("type").and_then(|v| v.as_str()) == Some("function_call") {
                    self.append_tool(
                        idx,
                        item.get("call_id").and_then(|v| v.as_str()),
                        item.get("name").and_then(|v| v.as_str()),
                        None,
                    )?;
                    if let Some(args) = item.get("arguments").and_then(|v| v.as_str()) {
                        if let Some(entry) = self.calls.get_mut(&idx) {
                            entry.args = args.to_string();
                        }
                    }
                }
            }
            if typ == "response.function_call_arguments.delta" {
                if let Some(d) = e.get("delta").and_then(|v| v.as_str()) {
                    self.append_tool(idx, None, None, Some(d))?;
                }
            }
            if typ == "response.completed" || typ == "response.incomplete" {
                if let Some(reason) = e
                    .get("response")
                    .and_then(|r| r.get("incomplete_details"))
                    .and_then(|d| d.get("reason"))
                    .and_then(|v| v.as_str())
                {
                    self.stop = reason.to_string();
                }
                self.complete = true;
            }
        }

        if let Some(th) = thought.filter(|s| !s.is_empty()) {
            frames.push(ide_frame(
                "reasoningContentEvent",
                &json!({ "text": th }),
                false,
            ));
        }
        if let Some(t) = text.filter(|s| !s.is_empty()) {
            self.emitted = true;
            frames.push(ide_frame(
                "assistantResponseEvent",
                &json!({ "content": t }),
                false,
            ));
        }
        Ok(())
    }
}

fn find_sse_boundary(s: &str) -> Option<(usize, usize)> {
    let b = s.as_bytes();
    let mut i = 0;
    while i + 1 < b.len() {
        if b[i] == b'\n' && b[i + 1] == b'\n' {
            return Some((i, 2));
        }
        if i + 3 < b.len() && b[i] == b'\r' && b[i + 1] == b'\n' && b[i + 2] == b'\r' && b[i + 3] == b'\n' {
            return Some((i, 4));
        }
        i += 1;
    }
    None
}

fn extract_sse_data(record: &str) -> Option<String> {
    let mut lines = Vec::new();
    for line in record.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(rest) = line.strip_prefix("data:") {
            lines.push(rest.strip_prefix(' ').unwrap_or(rest));
        }
    }
    if lines.is_empty() {
        None
    } else {
        Some(lines.join("\n"))
    }
}
