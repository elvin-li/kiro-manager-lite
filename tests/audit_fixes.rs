use kiro_account_lite_lib::backup::scheduler::run_backup_now;
use kiro_account_lite_lib::backup::{apply_backup, parse_backup, parse_backup_bytes};
use kiro_account_lite_lib::desktop::instance::{extract_arg_message, try_notify_existing};
use kiro_account_lite_lib::kiro::ide::is_local_url;
use kiro_account_lite_lib::kiro::settings::is_local_endpoint;
use kiro_account_lite_lib::proxy::convert::{
    build_responses_response, CollectedResult, ResponsesSseState, StreamUsage,
};
use kiro_account_lite_lib::proxy::keys::{proxy_key_usage, record_key_usage, reset_proxy_key_usage};
use kiro_account_lite_lib::proxy::server::{proxy_status, start_proxy, stop_proxy};
use kiro_account_lite_lib::proxy::session::drop_billing_header;
use kiro_account_lite_lib::store::aux::{
    is_aux_corrupted, read_aux_checked, set_aux_field, AuxReadResult,
};
use kiro_account_lite_lib::store::{
    encrypt_store_bytes, encrypt_store_bytes_in_dir, flush_store, flush_store_result,
    get_account_data, get_backup_dir, get_proxy_config, get_store_path,
    init_store_at, is_load_failed_locked, is_store_dirty, last_store_flush_error,
    save_proxy_config, set_account_data, set_key_data, set_proxy_api_keys, set_settings,
};
use kiro_account_lite_lib::types::{
    next_backup_at, Account, AccountStoreData, BackupCycle, KeyGatewayData,
    ProxyApiKey, ProxyKeyUsageRecord,
};
use kiro_account_lite_lib::ui::theme::parse_hex_color;
use kiro_account_lite_lib::utils::{now_ms, write_file_atomic_sync};
use serde_json::{json, Value};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Mutex;
use std::thread;

static GLOBAL_LOCK: Mutex<()> = Mutex::new(());

fn make_temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "kiro-audit-{label}-{}-{}",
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
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

// P1-02: Non-ASCII system prompt near byte index 27 must never panic.
#[test]
fn p1_02_drop_billing_header_multibyte_safe() {
    let tricky = format!("A{}", "你".repeat(12));
    assert_eq!(drop_billing_header(&tricky), tricky);

    let emoji = "🔥".repeat(12);
    assert_eq!(drop_billing_header(&emoji), emoji);

    let short_zh = "你好";
    assert_eq!(drop_billing_header(short_zh), short_zh);

    let with_header = "x-anthropic-billing-header: cc_version=1.0\n你好世界";
    assert_eq!(drop_billing_header(with_header), "你好世界");
}

// P1-04: Corrupt single section must engage load_failed_lock and never be overwritten.
#[test]
fn p1_04_corrupt_single_section_locks_store() {
    let _g = GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = make_temp_dir("p1-04");
    let store_path = dir.join("kiro-account-lite.json");

    let payload = json!({
        "accountData": {
            "version": 1,
            "accounts": [{
                "id": "safe-acc",
                "email": "safe@example.com",
                "credentials": { "accessToken": "a", "refreshToken": "r", "expiresAt": 1 }
            }],
            "groups": []
        },
        "keyData": "not-an-object-corrupt"
    });
    let orig = encrypt_store_bytes(&serde_json::to_vec(&payload).unwrap()).unwrap();
    fs::write(&store_path, &orig).unwrap();

    init_store_at(dir.clone());
    let loaded_accounts = get_account_data();
    assert_eq!(loaded_accounts.accounts.len(), 1);
    assert!(
        is_load_failed_locked(),
        "corrupt keyData section must engage load_failed_lock"
    );

    let _ = set_settings(json!({ "trayEnabled": false }));
    assert!(flush_store_result().is_err());
    assert_eq!(fs::read(&store_path).unwrap(), orig);

    let _ = fs::remove_dir_all(&dir);
}

// P1-05 / P1-06 / P1-07: Concurrent atomic writes & store failure retains dirty flag.
#[test]
fn p1_05_06_07_atomic_concurrent_writes_and_dirty_retention() {
    let _g = GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = make_temp_dir("p1-05-07");

    // P1-07: Hammer atomic writes concurrently on the same target file.
    let target = dir.join("concurrent.json");
    let mut handles = Vec::new();
    for t in 0..8usize {
        let p = target.clone();
        handles.push(thread::spawn(move || {
            for i in 0..25usize {
                let doc = serde_json::to_vec(&json!({ "thread": t, "iter": i, "pad": "x".repeat(256) })).unwrap();
                write_file_atomic_sync(&p, &doc).unwrap();
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    let final_val: Value = serde_json::from_slice(&fs::read(&target).unwrap()).unwrap();
    assert!(final_val.get("thread").is_some());
    assert!(final_val.get("iter").is_some());

    // P1-05: Unwritable path retains dirty flag and records error, then succeeds after fix.
    let bad_dir = make_temp_dir("p1-05-readonly");
    init_store_at(bad_dir.clone());
    let mut acc = Account::default();
    acc.id = "persist-me".to_string();
    acc.email = "persist@example.com".to_string();
    set_account_data(AccountStoreData {
        version: 1,
        accounts: vec![acc],
        ..Default::default()
    });
    // Replace store target path with a directory so rename fails deterministically even as root.
    let store_file = get_store_path();
    fs::create_dir_all(&store_file).unwrap();
    assert!(flush_store_result().is_err());
    assert!(is_store_dirty(), "dirty flag must stay true after failed flush");
    assert!(last_store_flush_error().is_some());

    // Remove the blocking directory and retry flush.
    fs::remove_dir(&store_file).unwrap();
    flush_store_result().unwrap();
    assert!(!is_store_dirty());
    assert!(last_store_flush_error().is_none());

    // Verify KMLR2 encryption & private permissions (P2-01).
    let raw = fs::read(&store_file).unwrap();
    assert!(raw.starts_with(b"KMLR2"), "store must be encrypted with KMLR2");
    assert!(!String::from_utf8_lossy(&raw).contains("persist@example.com"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let store_mode = fs::metadata(&store_file).unwrap().permissions().mode() & 0o777;
        let key_mode = fs::metadata(bad_dir.join(".store.key"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let dir_mode = fs::metadata(&bad_dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(store_mode, 0o600);
        assert_eq!(key_mode, 0o600);
        assert_eq!(dir_mode, 0o700);
    }

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&bad_dir);
}

// P1-01: Auto-backup encrypts credentials and applies 0700/0600 permissions.
#[tokio::test]
async fn p1_01_auto_backup_is_encrypted_and_private() {
    let _g = GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = make_temp_dir("p1-01");
    init_store_at(dir.clone());

    let mut acc = Account::default();
    acc.id = "secret-acc".to_string();
    acc.email = "alice@secret.example".to_string();
    acc.credentials.refresh_token = "rt_super_secret_token".to_string();
    set_account_data(AccountStoreData {
        version: 1,
        accounts: vec![acc],
        ..Default::default()
    });
    flush_store();

    let status = run_backup_now().await;
    assert!(status.last_error.is_none());
    assert!(status.count >= 1);

    let bdir = get_backup_dir();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let bdir_mode = fs::metadata(&bdir).unwrap().permissions().mode() & 0o777;
        assert_eq!(bdir_mode, 0o700);
    }

    let backup_entry = fs::read_dir(&bdir)
        .unwrap()
        .filter_map(|e| e.ok())
        .find(|e| e.file_name().to_string_lossy().starts_with("auto-"))
        .expect("auto backup file must exist");
    let raw = fs::read(backup_entry.path()).unwrap();
    assert!(raw.starts_with(b"KMLR2"));
    assert!(!String::from_utf8_lossy(&raw).contains("rt_super_secret_token"));
    assert!(!String::from_utf8_lossy(&raw).contains("alice@secret.example"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file_mode = fs::metadata(backup_entry.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600);
    }

    let parsed = parse_backup_bytes(&raw).unwrap();
    assert_eq!(
        parsed.sections["accounts"]["accounts"][0]["email"].as_str(),
        Some("alice@secret.example")
    );

    let _ = fs::remove_dir_all(&dir);
}

// P1-08 & P2-07: Atomic backup apply + defaultKey null clears stale default key.
#[test]
fn p1_08_and_p2_07_backup_atomicity_and_null_default_key() {
    let _g = GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = make_temp_dir("p1-08");
    init_store_at(dir.clone());

    let mut orig = Account::default();
    orig.id = "orig-acc".to_string();
    orig.email = "orig@example.com".to_string();
    set_account_data(AccountStoreData {
        version: 1,
        accounts: vec![orig],
        ..Default::default()
    });
    save_proxy_config(json!({
        "apiKey": "sk-old-default",
        "defaultKeyName": "old-name",
        "defaultKeyCreditLimit": 50.0
    }));
    flush_store();

    // Invalid apiKeys section after valid accounts section must fail with zero mutation.
    let bad_backup = json!({
        "format": "kiro-manager-lite-data",
        "schemaVersion": 1,
        "sections": {
            "accounts": {
                "accounts": [{
                    "id": "new-acc",
                    "email": "new@example.com",
                    "credentials": { "accessToken": "a", "refreshToken": "r", "expiresAt": 1 }
                }]
            },
            "apiKeys": {
                "keys": [{ "not_a_valid_key_object": true, "id": 12345 }]
            }
        }
    });
    let parsed_bad = parse_backup(&serde_json::to_string(&bad_backup).unwrap()).unwrap();
    assert!(apply_backup(&parsed_bad).is_err());
    assert_eq!(get_account_data().accounts[0].id, "orig-acc");

    // Valid backup with defaultKey: null must clear stale local default key.
    let clear_backup = json!({
        "format": "kiro-manager-lite-data",
        "schemaVersion": 1,
        "sections": {
            "proxyApiKeys": {
                "defaultKey": null,
                "keys": []
            }
        }
    });
    let parsed_clear = parse_backup(&serde_json::to_string(&clear_backup).unwrap()).unwrap();
    apply_backup(&parsed_clear).unwrap();
    let cfg = get_proxy_config();
    assert_eq!(cfg.api_key, "");
    assert_eq!(cfg.default_key_name, "");
    assert_eq!(cfg.default_key_credit_limit, 0.0);

    let _ = fs::remove_dir_all(&dir);
}

// P2-04: Corrupt aux store enters read-only lock and concurrent updates preserve all fields.
#[test]
fn p2_04_aux_store_corrupt_lock_and_concurrent_updates() {
    let _g = GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = make_temp_dir("p2-04");
    init_store_at(dir.clone());

    let corrupt_path = dir.join("aux-corrupt.json");
    let sentinel = b"{ broken json";
    fs::write(&corrupt_path, sentinel).unwrap();
    assert!(matches!(
        read_aux_checked("aux-corrupt"),
        AuxReadResult::Corrupt(_)
    ));
    assert!(is_aux_corrupted("aux-corrupt"));
    set_aux_field("aux-corrupt", "x", &1);
    assert_eq!(fs::read(&corrupt_path).unwrap(), sentinel);

    // Concurrent updates to distinct fields must not clobber each other.
    let mut handles = Vec::new();
    for i in 0..8usize {
        handles.push(thread::spawn(move || {
            for j in 0..10usize {
                let k = format!("f_{i}_{j}");
                set_aux_field("aux-concurrent", &k, &(i * 100 + j));
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    match read_aux_checked("aux-concurrent") {
        AuxReadResult::Ok(val) => {
            assert_eq!(val.as_object().unwrap().len(), 80);
        }
        other => panic!("expected Ok aux object, got {other:?}"),
    }

    let _ = fs::remove_dir_all(&dir);
}

// P2-05 & P2-09: Over-quota 429 key rejected on internal/search/admin; body limit enforces payloadLimitKB.
#[tokio::test]
async fn p2_05_and_p2_09_over_quota_429_and_payload_limit() {
    let _g = GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = make_temp_dir("p2-05-09");
    init_store_at(dir.clone());
    set_key_data(KeyGatewayData::default());

    let port = free_port();
    save_proxy_config(json!({
        "port": port,
        "apiKey": "sk-admin-main",
        "requireApiKey": true,
        "enabled": true,
        "payloadLimitKB": 256
    }));
    set_proxy_api_keys(vec![ProxyApiKey {
        id: "k-limited".to_string(),
        name: "limited".to_string(),
        key: "sk-over-quota".to_string(),
        credit_limit: 1.0,
        enabled: true,
        created_at: now_ms(),
        is_default: None,
        extra: Default::default(),
    }]);
    reset_proxy_key_usage("k-limited");
    record_key_usage(
        "k-limited",
        ProxyKeyUsageRecord {
            at: now_ms(),
            model: "claude-sonnet-4.5".to_string(),
            protocol: "anthropic".to_string(),
            ok: true,
            credits: 5.0,
            input_tokens: 10,
            output_tokens: 10,
            duration_ms: 10,
        },
    );

    let status = start_proxy().await.unwrap();
    assert!(status.running);
    let client = reqwest::Client::builder().http1_only().build().unwrap();

    for path in [
        "/internal/web-search?q=rust",
        "/internal/kiro-models",
        "/admin/status",
    ] {
        let resp = client
            .get(format!("http://127.0.0.1:{port}{path}"))
            .header("Authorization", "Bearer sk-over-quota")
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status().as_u16(),
            429,
            "over-quota key must receive 429 on {path}"
        );
    }

    let kimi_resp = client
        .post(format!("http://127.0.0.1:{port}/kimi/search"))
        .header("Authorization", "Bearer sk-over-quota")
        .json(&json!({ "text_query": "rust" }))
        .send()
        .await
        .unwrap();
    assert_eq!(kimi_resp.status().as_u16(), 429);

    // P2-09: Payload > 256 KiB returns 413.
    let big_body = "a".repeat(300 * 1024);
    let too_large = client
        .post(format!("http://127.0.0.1:{port}/v1/messages"))
        .header("x-api-key", "sk-admin-main")
        .header("content-type", "application/json")
        .body(format!(r#"{{"model":"claude-sonnet-4.5","messages":[{{"role":"user","content":"{big_body}"}}]}}"#))
        .send()
        .await
        .unwrap();
    assert_eq!(too_large.status().as_u16(), 413);

    stop_proxy();
    assert!(!proxy_status().running);
    let _ = fs::remove_dir_all(&dir);
}

// P2-06: Key recent usage bounded to 200 entries and 30-day retention.
#[test]
fn p2_06_key_recent_usage_is_bounded() {
    let _g = GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = make_temp_dir("p2-06");
    init_store_at(dir.clone());
    reset_proxy_key_usage("k-bound");

    let now = now_ms();
    // Insert one expired record (>30 days old).
    record_key_usage(
        "k-bound",
        ProxyKeyUsageRecord {
            at: now - 31 * 24 * 60 * 60 * 1000,
            model: "old-model".to_string(),
            protocol: "anthropic".to_string(),
            ok: true,
            credits: 1.0,
            input_tokens: 1,
            output_tokens: 1,
            duration_ms: 1,
        },
    );
    // Insert 250 fresh records.
    for i in 0..250i64 {
        record_key_usage(
            "k-bound",
            ProxyKeyUsageRecord {
                at: now + i,
                model: "m".to_string(),
                protocol: "anthropic".to_string(),
                ok: true,
                credits: 0.1,
                input_tokens: 1,
                output_tokens: 1,
                duration_ms: 1,
            },
        );
    }

    let u = proxy_key_usage("k-bound");
    assert_eq!(u.recent.len(), 200);
    assert!(u.recent.iter().all(|r| r.model != "old-model"));
    assert_eq!(u.total.requests, 251);

    let _ = fs::remove_dir_all(&dir);
}

// P2-08: nHours backup schedule must not accumulate minute offsets.
#[test]
fn p2_08_nhours_schedule_does_not_drift() {
    use chrono::{Local, TimeZone, Timelike};
    let start = Local
        .with_ymd_and_hms(2026, 12, 20, 1, 30, 0)
        .single()
        .unwrap()
        .timestamp_millis();
    let cycle = BackupCycle {
        cycle_type: "nHours".to_string(),
        n: 1,
        weekday: 1,
        day: 1,
        hour: 12,
        minute: 30,
    };

    let mut cur = start;
    for expected_hour in [2u32, 3, 4, 5] {
        cur = next_backup_at(&cycle, cur);
        let dt = Local.timestamp_millis_opt(cur).single().unwrap();
        assert_eq!(dt.hour(), expected_hour);
        assert_eq!(dt.minute(), 30);
    }

    let cycle2 = BackupCycle { n: 2, ..cycle };
    let mut cur2 = start;
    for expected_hour in [3u32, 5, 7] {
        cur2 = next_backup_at(&cycle2, cur2);
        let dt = Local.timestamp_millis_opt(cur2).single().unwrap();
        assert_eq!(dt.hour(), expected_hour);
        assert_eq!(dt.minute(), 30);
    }
}

// P2-10: Responses API marks length truncation as incomplete.
#[test]
fn p2_10_responses_api_handles_length_truncation() {
    let usage = StreamUsage {
        input_tokens: 12,
        output_tokens: 100,
    };
    let truncated = CollectedResult {
        search_blocks: Vec::new(),
        text: "partial".to_string(),
        thinking: String::new(),
        tool_calls: Vec::new(),
        stop_reason: "max_tokens".to_string(),
        usage: usage.clone(),
    };
    let non_stream = build_responses_response("gpt-5", &truncated, None);
    assert_eq!(non_stream["status"], "incomplete");
    assert_eq!(non_stream["incomplete_details"]["reason"], "max_output_tokens");

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut writer = ResponsesSseState::new(tx, "gpt-5".to_string(), None);
    writer.start();
    writer.text("partial");
    writer.finish("max_tokens", &usage);
    let mut stream_text = String::new();
    while let Ok(chunk) = rx.try_recv() {
        stream_text.push_str(&String::from_utf8_lossy(&chunk));
    }
    assert!(stream_text.contains("response.incomplete"));
    assert!(stream_text.contains("max_output_tokens"));
    assert!(!stream_text.contains("response.completed"));
}

// P2-11, P2-12, P3-02: Non-ASCII color parsing, single-instance handshake, exact loopback URL checks.
#[test]
fn p2_11_p2_12_p3_02_safety_and_protocol_checks() {
    // P2-11: parse_hex_color with multibyte UTF-8 of byte length 6 must not panic.
    let fb = egui::Color32::from_rgb(1, 2, 3);
    assert_eq!(parse_hex_color("a你bc", fb), fb);
    assert_eq!(parse_hex_color("#7c3aed", fb), egui::Color32::from_rgb(0x7c, 0x3a, 0xed));

    // P2-12: extract_arg_message forwards kiro-manager-lite:// and kml:// URLs.
    let args = vec![
        "bin".to_string(),
        "kiro-manager-lite://open/settings".to_string(),
    ];
    assert_eq!(extract_arg_message(&args), "URL kiro-manager-lite://open/settings");
    let kml_args = vec!["bin".to_string(), "kml://open/home".to_string()];
    assert_eq!(extract_arg_message(&kml_args), "URL kml://open/home");

    // Stale TCP listener that does not reply OK <nonce> must be rejected.
    let stale_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let stale_addr = stale_listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        if let Ok((mut s, _)) = stale_listener.accept() {
            let mut buf = [0u8; 64];
            let _ = s.read(&mut buf);
            let _ = s.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n");
        }
    });
    assert!(!try_notify_existing(&format!("{stale_addr} abcdef123456 9999"), "SHOW"));
    let _ = server.join();

    // P3-02: Loopback checks must parse URLs strictly.
    assert!(is_local_endpoint("http://127.0.0.1:8080/foo"));
    assert!(is_local_endpoint("https://localhost:443"));
    assert!(is_local_endpoint("http://[::1]:19830"));
    assert!(!is_local_endpoint("http://localhost.evil.com"));
    assert!(!is_local_endpoint("http://127.0.0.1.evil.com"));

    assert!(is_local_url("http://127.0.0.2:9000"));
    assert!(is_local_url("http://localhost/test"));
    assert!(is_local_url("http://[::1]:8991"));
    assert!(!is_local_url("http://localhost.evil.com"));
    assert!(!is_local_url("http://127.0.0.1.evil.com"));
}

// Verify KMLR2 encrypt_store_bytes_in_dir is unique per installation dir.
#[test]
fn p2_01_per_install_key_isolates_directories() {
    let dir_a = make_temp_dir("p2-01-a");
    let dir_b = make_temp_dir("p2-01-b");

    let ct_a = encrypt_store_bytes_in_dir(&dir_a, br#"{"secret":"yes"}"#).unwrap();
    let _ = encrypt_store_bytes_in_dir(&dir_b, br#"{"secret":"other"}"#).unwrap();
    assert!(
        kiro_account_lite_lib::store::decrypt_store_bytes_in_dir(&dir_b, &ct_a).is_err(),
        "ciphertext encrypted with dir_a key must not decrypt with dir_b key"
    );

    let _ = fs::remove_dir_all(&dir_a);
    let _ = fs::remove_dir_all(&dir_b);
}
