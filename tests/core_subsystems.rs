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
use std::sync::{Arc, Mutex};
use zip::ZipArchive;

static STORE_TEST_LOCK: Mutex<()> = Mutex::new(());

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
    let _guard = STORE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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

#[test]
fn relay_provider_normalization_and_endpoints() {
    use kiro_account_lite_lib::relay::{
        clean_protocols, normalize_base_url, parse_model_list, relay_endpoints,
    };

    assert_eq!(
        normalize_base_url("https://api.example.com/v1/").unwrap(),
        "https://api.example.com/v1"
    );
    assert_eq!(
        normalize_base_url("https://api.example.com").unwrap(),
        "https://api.example.com"
    );
    assert!(normalize_base_url("not-a-url").is_err());

    let (openai_base, anthropic_base) = relay_endpoints("https://api.example.com/v1");
    assert!(openai_base.contains("api.example.com"));
    assert!(anthropic_base.contains("api.example.com"));

    let protos = clean_protocols(&[
        "openai".to_string(),
        "bogus".to_string(),
        "anthropic".to_string(),
        "openai".to_string(),
    ]);
    assert_eq!(protos, vec!["anthropic", "openai"]);

    let body = json!({
        "data": [
            { "id": "claude-sonnet-4-5" },
            { "id": "gpt-4o" }
        ]
    });
    let parsed = parse_model_list(&body);
    assert_eq!(parsed.len(), 2);
}

#[test]
fn proxy_session_sticky_and_cache_meter() {
    use kiro_account_lite_lib::proxy::cache_meter::{
        clear_cache_meter, meter_prompt_cache_at, prompt_prefixes,
    };
    use kiro_account_lite_lib::proxy::convert::NormMessage;
    use kiro_account_lite_lib::proxy::session::{
        bind_session, clear_sessions, order_by_session,
    };

    clear_sessions();
    let members = vec!["a", "b", "c"];
    let (ordered1, outcome1, bound1) = order_by_session(members.clone(), "sess-1", |id| id);
    assert_eq!(outcome1, "assign");
    assert_eq!(bound1, None);
    assert_eq!(ordered1[0], "a");

    bind_session("sess-1", "b");
    let (ordered2, outcome2, bound2) = order_by_session(members.clone(), "sess-1", |id| id);
    assert_eq!(outcome2, "hit");
    assert_eq!(bound2.as_deref(), Some("b"));
    assert_eq!(ordered2[0], "b");

    let (ordered3, outcome3, _) = order_by_session(vec!["a", "c"], "sess-1", |id| id);
    assert_eq!(outcome3, "reassign");
    assert_eq!(ordered3[0], "a");
    clear_sessions();

    clear_cache_meter();
    let msg = vec![NormMessage {
        role: "user".to_string(),
        text: "hello world".to_string(),
        images: Vec::new(),
        tool_uses: Vec::new(),
        tool_results: Vec::new(),
    }];
    let prefixes = prompt_prefixes("system prompt", &[], &msg);
    let miss = meter_prompt_cache_at("scope-1", &prefixes, 2000, 1_000_000);
    assert_eq!(miss.read_tokens, 0);
    let hit = meter_prompt_cache_at("scope-1", &prefixes, 2000, 1_001_000);
    assert!(hit.read_tokens > 0);
    clear_cache_meter();
}

#[test]
fn skip_exhausted_refresh_rules_respect_exemptions() {
    use kiro_account_lite_lib::accounts::scheduler::{
        account_refresh_plan, is_account_usage_exhausted, key_usage_skip_reason,
        skips_exhausted_key, UsageSkipReason,
    };
    use kiro_account_lite_lib::types::ResourceDetail;

    let now = 1_800_000_000_000i64;
    let future_reset = Some(now + 86_400_000);

    let mut exhausted = Account::default();
    exhausted.id = "ex-1".to_string();
    exhausted.status = "active".to_string();
    exhausted.is_active = false;
    exhausted.usage.current = 50.0;
    exhausted.usage.limit = 50.0;
    exhausted.subscription.expires_at = future_reset;

    assert!(is_account_usage_exhausted(&exhausted, now));
    assert!(skips_exhausted_key(&exhausted, true, now));
    let plan = account_refresh_plan(&exhausted, true, true, true, true, now);
    assert!(!plan.key);
    assert!(!plan.usage);
    assert_eq!(plan.reason, Some(UsageSkipReason::Exhausted));

    // IDE 当前激活账号不跳过密钥刷新
    let mut active_ide = exhausted.clone();
    active_ide.is_active = true;
    assert!(!skips_exhausted_key(&active_ide, true, now));
    let active_plan = account_refresh_plan(&active_ide, true, true, true, true, now);
    assert!(active_plan.key);
    assert!(!active_plan.usage);

    // 开启超额付费（overage_enabled）不算用完
    let mut overage = exhausted.clone();
    overage.usage.resource_detail = Some(ResourceDetail {
        overage_enabled: Some(true),
        ..Default::default()
    });
    assert!(!is_account_usage_exhausted(&overage, now));
    let overage_plan = account_refresh_plan(&overage, true, true, true, true, now);
    assert!(overage_plan.key);
    assert!(overage_plan.usage);

    // API Key 用量用完跳过
    let mut key = KeyEntry::default();
    key.id = "k-ex".to_string();
    key.used_credits = Some(100.0);
    key.total_credits = Some(100.0);
    key.next_reset_at = future_reset;
    assert_eq!(
        key_usage_skip_reason(&key, true, now),
        Some(UsageSkipReason::Exhausted)
    );
    assert_eq!(key_usage_skip_reason(&key, false, now), None);
}

#[test]
fn credits_calculator_and_i18n_and_v1052_store_compat() {
    use kiro_account_lite_lib::i18n::{
        fallback_chain, lang_dict_len, resolve_language_setting, set_language, t_fmt, LANGUAGES,
    };
    use kiro_account_lite_lib::store::get_settings;
    use kiro_account_lite_lib::tools::credits_calc::{
        calc_kiro_credits_with_rate, RULES_EFFECTIVE_MS,
    };

    // Credit Calculator math
    let calc = calc_kiro_credits_with_rate(RULES_EFFECTIVE_MS + 10 * 86_400_000, true, 7.2);
    assert_eq!(calc.rows.len(), 5);
    let pro = calc.rows.iter().find(|r| r.name == "Kiro Pro").unwrap();
    assert!(pro.fee > 0.0 && pro.fee_cny > pro.fee);
    assert!(pro.due < pro.fee); // first-upgrade discount applied

    // 6-language i18n bundles & fallback chain
    assert_eq!(LANGUAGES.len(), 6);
    for meta in LANGUAGES {
        assert!(
            lang_dict_len(meta.code) >= 3000,
            "locale {} has too few keys: {}",
            meta.code,
            lang_dict_len(meta.code)
        );
    }
    assert_eq!(resolve_language_setting("en", &[]), "en");
    let chain = fallback_chain("zh-TW");
    assert_eq!(chain[0], "zh-TW");
    assert!(chain.contains(&"zh-CN"));

    let prev = set_language("en");
    let formatted = t_fmt("app.navAccountsCount", &[("count", "12")]);
    assert!(formatted.contains("12"));
    set_language(&prev);

    // v1.0.52 StoreSchema lossless backward compatibility
    let _guard = STORE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = make_temp_dir("v1052-compat");
    let legacy_store = json!({
        "accountData": {
            "version": 1,
            "accounts": [{
                "id": "legacy-1",
                "email": "legacy@example.com",
                "credentials": {
                    "accessToken": "tok-a",
                    "refreshToken": "tok-r",
                    "expiresAt": 0
                }
            }],
            "activeAccountId": "legacy-1"
        },
        "keyData": {
            "keys": [{
                "id": "legacy-k1",
                "key": "ksk_legacy",
                "region": "us-east-1"
            }]
        },
        "settings": {
            "theme": "light",
            "proxyEnabled": false
        }
    });
    fs::write(
        dir.join("kiro-account-lite.json"),
        serde_json::to_string_pretty(&legacy_store).unwrap(),
    )
    .unwrap();
    init_store_at(dir.clone());
    assert_eq!(get_account_data().accounts.len(), 1);
    assert_eq!(get_account_data().accounts[0].email, "legacy@example.com");
    assert_eq!(get_key_data().keys.len(), 1);
    assert_eq!(get_key_data().keys[0].key, "ksk_legacy");
    let settings = get_settings();
    assert_eq!(settings.language, "zh-CN");
    assert_eq!(settings.batch_concurrency, 3);
    assert_eq!(settings.key_usage_api_type, "management");
    assert!(settings.cloud_enabled);
    assert_eq!(settings.cloud_url, "https://kiro.life");
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn direct_cloud_channel_async_round_trip() {
    use aes_gcm::aead::{Aead, KeyInit};
    use aes_gcm::{Aes256Gcm, Nonce};
    use hkdf::Hkdf;
    use kiro_account_lite_lib::net::direct_channel::DirectChannel;
    use sha2::Sha256;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use x25519_dalek::{PublicKey, StaticSecret};

    let (client_io, mut server_io) = tokio::io::duplex(16 * 1024);
    let server_secret = StaticSecret::from([7u8; 32]);
    let server_pub = PublicKey::from(&server_secret);

    let server_task = tokio::spawn(async move {
        let mut client_pub_bytes = [0u8; 32];
        server_io.read_exact(&mut client_pub_bytes).await.unwrap();
        let client_pub = PublicKey::from(client_pub_bytes);
        let shared = server_secret.diffie_hellman(&client_pub);
        let hk = Hkdf::<Sha256>::new(None, shared.as_bytes());
        let mut okm = [0u8; 64];
        hk.expand(b"kiro-direct-v1 handshake", &mut okm).unwrap();
        let c2s = Aes256Gcm::new_from_slice(&okm[..32]).unwrap();
        let s2c = Aes256Gcm::new_from_slice(&okm[32..64]).unwrap();

        let mut len_buf = [0u8; 4];
        server_io.read_exact(&mut len_buf).await.unwrap();
        let frame_len = u32::from_be_bytes(len_buf) as usize;
        let mut ct = vec![0u8; frame_len];
        server_io.read_exact(&mut ct).await.unwrap();
        let mut nonce = [0u8; 12];
        nonce[4..12].copy_from_slice(&0u64.to_be_bytes());
        let pt = c2s.decrypt(Nonce::from_slice(&nonce), ct.as_slice()).unwrap();
        assert_eq!(pt, b"ping-direct");

        let reply_ct = s2c
            .encrypt(Nonce::from_slice(&nonce), b"pong-direct".as_slice())
            .unwrap();
        server_io
            .write_all(&(reply_ct.len() as u32).to_be_bytes())
            .await
            .unwrap();
        server_io.write_all(&reply_ct).await.unwrap();
        server_io.flush().await.unwrap();
    });

    let mut ch = DirectChannel::new(client_io, server_pub.to_bytes()).unwrap();
    ch.write_all(b"ping-direct").await.unwrap();
    ch.flush().await.unwrap();
    let mut out = [0u8; 11];
    ch.read_exact(&mut out).await.unwrap();
    assert_eq!(&out, b"pong-direct");
    server_task.await.unwrap();
}
