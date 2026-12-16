use kiro_account_lite_lib::backup::{apply_backup, build_backup, parse_backup, summarize_backup};
use kiro_account_lite_lib::export::xlsx::build_xlsx;
use kiro_account_lite_lib::gateway::server::{
    gateway_running, start_gateway, stop_gateway, KeyCredential,
};
use kiro_account_lite_lib::net::event_stream::{json_of, take_frames};
use kiro_account_lite_lib::proxy::convert::{
    build_anthropic_response, build_gemini_response, build_open_ai_response,
    build_responses_response, map_proxy_model, normalize_anthropic_request,
    normalize_gemini_request, normalize_open_ai_request, normalize_responses_request,
    CollectedResult, StreamUsage,
};
use kiro_account_lite_lib::proxy::server::{proxy_status, start_proxy, stop_proxy};
use kiro_account_lite_lib::store::{
    get_account_data, get_key_data, init_store_at, reset_store_data, save_proxy_config,
    set_account_data, set_key_data,
};
use kiro_account_lite_lib::types::{
    Account, AccountStoreData, KeyEntry, KeyGatewayData, XlsxColumn, XlsxSheet,
};
use serde_json::{json, Map, Value};
use std::fs;
use std::io::{Cursor, Read};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use zip::ZipArchive;

fn make_temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "kiro-subsystems-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

fn build_test_event_frame(event_type: &str, payload: &[u8]) -> Vec<u8> {
    let mut headers = Vec::new();
    let name = b":event-type";
    headers.push(name.len() as u8);
    headers.extend_from_slice(name);
    headers.push(7u8); // string
    headers.extend_from_slice(&(event_type.len() as u16).to_be_bytes());
    headers.extend_from_slice(event_type.as_bytes());

    let headers_len = headers.len() as u32;
    let total_len = 12 + headers_len + (payload.len() as u32) + 4;
    let mut frame = Vec::with_capacity(total_len as usize);
    frame.extend_from_slice(&total_len.to_be_bytes());
    frame.extend_from_slice(&headers_len.to_be_bytes());
    frame.extend_from_slice(&[0u8; 4]); // prelude CRC
    frame.extend_from_slice(&headers);
    frame.extend_from_slice(payload);
    frame.extend_from_slice(&[0u8; 4]); // message CRC
    frame
}

#[test]
fn event_stream_and_cbor_roundtrip() {
    let payload = br#"{"content":"hello"}"#;
    let mut buf = build_test_event_frame("assistantResponseEvent", payload);
    buf.extend_from_slice(&[0x00, 0x00, 0x00, 0x20]); // partial trailing frame

    let (frames, rest) = take_frames(&buf);
    assert_eq!(frames.len(), 1);
    assert_eq!(
        frames[0].headers.get(":event-type").map(String::as_str),
        Some("assistantResponseEvent")
    );
    let obj = json_of(&frames[0].payload);
    assert_eq!(obj.get("content").and_then(|v| v.as_str()), Some("hello"));
    assert_eq!(rest.len(), 4);

    // CBOR round-trip with ciborium
    let val = json!({ "model": "claude-sonnet-4.5", "ok": true, "n": 3 });
    let mut encoded = Vec::new();
    ciborium::into_writer(&val, &mut encoded).unwrap();
    let decoded: Value = ciborium::from_reader(encoded.as_slice()).unwrap();
    assert_eq!(decoded, val);
}

#[test]
fn xlsx_export_produces_valid_zip_and_hyperlinks() {
    let sheet = XlsxSheet {
        name: "Accounts:Test/Sheet".to_string(),
        columns: vec![
            XlsxColumn {
                title: "Email".to_string(),
                width: Some(28.0),
                format: None,
                decimals: None,
            },
            XlsxColumn {
                title: "Credits".to_string(),
                width: Some(12.0),
                format: Some("number".to_string()),
                decimals: Some(2),
            },
            XlsxColumn {
                title: "Link".to_string(),
                width: Some(36.0),
                format: Some("link".to_string()),
                decimals: None,
            },
        ],
        rows: vec![vec![
            json!("user&<test>@example.com"),
            json!(12.345),
            json!("https://app.kiro.dev/?a=1&b=2"),
        ]],
    };

    let bytes = build_xlsx(&sheet).unwrap();
    let mut zip = ZipArchive::new(Cursor::new(bytes)).unwrap();

    let mut content_types = String::new();
    zip.by_name("[Content_Types].xml")
        .unwrap()
        .read_to_string(&mut content_types)
        .unwrap();
    assert!(content_types.contains("spreadsheetml.sheet.main+xml"));

    let mut sheet_xml = String::new();
    zip.by_name("xl/worksheets/sheet1.xml")
        .unwrap()
        .read_to_string(&mut sheet_xml)
        .unwrap();
    assert!(sheet_xml.contains("user&amp;&lt;test&gt;@example.com"));

    let mut rels_xml = String::new();
    zip.by_name("xl/worksheets/_rels/sheet1.xml.rels")
        .unwrap()
        .read_to_string(&mut rels_xml)
        .unwrap();
    assert!(rels_xml.contains("https://app.kiro.dev/?a=1&amp;b=2"));
}

#[test]
fn proxy_protocol_conversions_work() {
    let mapped = map_proxy_model("claude-sonnet-4-5-20250929-thinking", "claude-sonnet-4.5", None);
    assert_eq!(mapped.model_id, "claude-sonnet-4.5");
    assert!(mapped.thinking);

    let anthropic_body: Map<String, Value> = serde_json::from_value(json!({
        "model": "claude-sonnet-4.5",
        "system": "You are concise.",
        "messages": [{ "role": "user", "content": "Hi" }]
    }))
    .unwrap();
    let norm_a = normalize_anthropic_request(&anthropic_body);
    assert_eq!(norm_a.system, "You are concise.");
    assert_eq!(norm_a.messages.len(), 1);

    let openai_body: Map<String, Value> = serde_json::from_value(json!({
        "model": "gpt-4o",
        "messages": [
            { "role": "system", "content": "sys" },
            { "role": "user", "content": "hello" }
        ]
    }))
    .unwrap();
    let norm_o = normalize_open_ai_request(&openai_body);
    assert_eq!(norm_o.system, "sys");
    assert_eq!(norm_o.messages.len(), 1);

    let responses_body: Map<String, Value> = serde_json::from_value(json!({
        "model": "gpt-5",
        "instructions": "be brief",
        "input": [{ "role": "user", "content": [{ "type": "input_text", "text": "ping" }] }]
    }))
    .unwrap();
    let norm_r = normalize_responses_request(&responses_body);
    assert_eq!(norm_r.system, "be brief");

    let gemini_body: Map<String, Value> = serde_json::from_value(json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hey" }] }]
    }))
    .unwrap();
    let norm_g = normalize_gemini_request(&gemini_body, "gemini-2.5-pro", false);
    assert_eq!(norm_g.messages.len(), 1);

    let collected = CollectedResult {
        search_blocks: Vec::new(),
        text: "pong".to_string(),
        thinking: "ponder".to_string(),
        tool_calls: Vec::new(),
        stop_reason: "end_turn".to_string(),
        usage: StreamUsage {
            input_tokens: 10,
            output_tokens: 4,
        },
    };
    assert_eq!(
        build_anthropic_response("claude-sonnet-4.5", &collected)["role"],
        "assistant"
    );
    assert_eq!(
        build_open_ai_response("gpt-4o", &collected)["choices"][0]["message"]["content"],
        "pong"
    );
    assert_eq!(
        build_responses_response("gpt-5", &collected, None)["status"],
        "completed"
    );
    assert_eq!(
        build_gemini_response("gemini-2.5-pro", &collected)["candidates"][0]["content"]["role"],
        "model"
    );
}

#[test]
fn cli_auth_sqlite_schema_roundtrip() {
    let dir = make_temp_dir("sqlite");
    let db = dir.join("data.sqlite3");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        "CREATE TABLE auth_kv (key TEXT PRIMARY KEY, value TEXT NOT NULL);
         CREATE TABLE state (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
    )
    .unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO auth_kv (key, value) VALUES (?1, ?2)",
        ["kirocli:social:token", r#"{"refresh_token":"rt-1"}"#],
    )
    .unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO state (key, value) VALUES (?1, ?2)",
        ["auth.idc.region", r#""us-east-1""#],
    )
    .unwrap();
    let tok: String = conn
        .query_row(
            "SELECT value FROM auth_kv WHERE key = 'kirocli:social:token'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(tok.contains("rt-1"));
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn store_backup_proxy_and_gateway_loopback() {
    let dir = make_temp_dir("loopback");
    init_store_at(dir.clone());

    let mut acc = Account::default();
    acc.id = "bk-acc".to_string();
    acc.email = "bk@example.com".to_string();
    set_account_data(AccountStoreData {
        version: 1,
        accounts: vec![acc],
        active_account_id: Some("bk-acc".to_string()),
        ..Default::default()
    });

    let mut key = KeyEntry::default();
    key.id = "bk-key".to_string();
    key.key = "ksk_bk".to_string();
    set_key_data(KeyGatewayData {
        keys: vec![key],
        ..Default::default()
    });

    let backup_json = build_backup();
    let parsed = parse_backup(&backup_json).unwrap();
    let summary = summarize_backup(&parsed);
    assert_eq!(summary.accounts, Some(1));
    assert_eq!(summary.api_keys, Some(1));

    reset_store_data();
    assert!(get_account_data().accounts.is_empty());
    apply_backup(&parsed).unwrap();
    assert_eq!(get_account_data().accounts.len(), 1);
    assert_eq!(get_key_data().keys.len(), 1);

    // 1) Proxy loopback HTTP test (/v1/models & unauthorized rejection)
    let p_port = free_port();
    save_proxy_config(json!({
        "port": p_port,
        "apiKey": "test-proxy-secret",
        "requireApiKey": true,
        "enabled": true
    }));
    let status = start_proxy().await.unwrap();
    assert!(status.running);
    assert_eq!(proxy_status().port, p_port);

    let client = reqwest::Client::builder().http1_only().build().unwrap();
    let unauth_resp = client
        .post(format!("http://127.0.0.1:{p_port}/v1/messages"))
        .header("x-api-key", "wrong-key")
        .json(&json!({ "model": "claude-sonnet-4.5", "messages": [{ "role": "user", "content": "hi" }] }))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_resp.status().as_u16(), 401);

    let models_resp = client
        .get(format!("http://127.0.0.1:{p_port}/v1/models"))
        .header("Authorization", "Bearer test-proxy-secret")
        .send()
        .await
        .unwrap();
    assert_eq!(models_resp.status().as_u16(), 200);
    let models_json: Value = models_resp.json().await.unwrap();
    assert!(models_json["data"].is_array());
    stop_proxy();
    assert!(!proxy_status().running);

    // 2) Gateway KRS + CPS loopback HTTP test
    let krs_port = free_port();
    let cps_port = free_port();
    start_gateway(
        krs_port,
        cps_port,
        Arc::new(|| {
            Some(KeyCredential {
                id: "k1".to_string(),
                key: "ksk_1".to_string(),
            })
        }),
        Arc::new(|| "us-east-1".to_string()),
        None,
    )
    .await
    .unwrap();
    assert!(gateway_running());

    let gw_unknown = client
        .get(format!("http://127.0.0.1:{krs_port}/unknown-route"))
        .send()
        .await
        .unwrap();
    assert_eq!(gw_unknown.status().as_u16(), 404);
    stop_gateway();
    assert!(!gateway_running());

    let _ = fs::remove_dir_all(&dir);
}
