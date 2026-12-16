use serde_json::{Map, Value};
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct EventFrame {
    pub headers: HashMap<String, String>,
    pub payload: Vec<u8>,
}

fn header_value_size(buf: &[u8], offset: usize, typ: u8) -> Option<usize> {
    match typ {
        0 | 1 => Some(0),
        2 => Some(1),
        3 => Some(2),
        4 => Some(4),
        5 | 8 => Some(8),
        6 | 7 => {
            if buf.len() < offset + 2 {
                return None;
            }
            let len = u16::from_be_bytes([buf[offset], buf[offset + 1]]) as usize;
            Some(2 + len)
        }
        9 => Some(16),
        _ => Some(0),
    }
}

fn parse_headers(buf: &[u8]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut i = 0;
    while i < buf.len() {
        let name_len = buf[i] as usize;
        i += 1;
        if i + name_len >= buf.len() {
            break;
        }
        let name = String::from_utf8_lossy(&buf[i..i + name_len]).into_owned();
        i += name_len;
        let typ = buf[i];
        i += 1;
        let Some(size) = header_value_size(buf, i, typ) else {
            break;
        };
        if i + size > buf.len() {
            break;
        }
        if typ == 7 && size >= 2 {
            let val = String::from_utf8_lossy(&buf[i + 2..i + size]).into_owned();
            out.insert(name, val);
        }
        i += size;
    }
    out
}

pub fn take_frames(buffer: &[u8]) -> (Vec<EventFrame>, Vec<u8>) {
    let mut frames = Vec::new();
    let mut offset = 0;
    while buffer.len().saturating_sub(offset) >= 16 {
        let total = u32::from_be_bytes([
            buffer[offset],
            buffer[offset + 1],
            buffer[offset + 2],
            buffer[offset + 3],
        ]) as usize;
        if total < 16 || buffer.len() - offset < total {
            break;
        }
        let headers_len = u32::from_be_bytes([
            buffer[offset + 4],
            buffer[offset + 5],
            buffer[offset + 6],
            buffer[offset + 7],
        ]) as usize;
        let headers_start = offset + 12;
        let payload_start = headers_start.saturating_add(headers_len);
        let payload_end = offset + total - 4;
        if payload_start > payload_end || payload_end > buffer.len() {
            offset += total;
            continue;
        }
        frames.push(EventFrame {
            headers: parse_headers(&buffer[headers_start..payload_start]),
            payload: buffer[payload_start..payload_end].to_vec(),
        });
        offset += total;
    }
    (frames, buffer[offset..].to_vec())
}

pub fn json_of(payload: &[u8]) -> Map<String, Value> {
    if payload.is_empty() {
        return Map::new();
    }
    serde_json::from_slice::<Value>(payload)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}
