use kiro_account_lite_lib::backup::scheduler::run_backup_now;
use kiro_account_lite_lib::backup::{apply_backup, build_backup_result, parse_backup, parse_backup_bytes, DataFile};
use kiro_account_lite_lib::desktop::instance::{
    extract_arg_message, try_acquire_single_instance_in_dir, try_notify_existing,
};
use kiro_account_lite_lib::export::{export_xlsx_to_path, export_zip_to_path};
use kiro_account_lite_lib::kiro::ide::is_local_url;
use kiro_account_lite_lib::kiro::settings::is_local_endpoint;
use kiro_account_lite_lib::proxy::convert::{
    build_responses_response, map_proxy_model, normalize_stop_reason, CollectedResult,
    ResponsesSseState, StreamToolCall, StreamUsage,
};
use kiro_account_lite_lib::proxy::keys::{proxy_key_usage, record_key_usage, reset_proxy_key_usage};
use kiro_account_lite_lib::proxy::server::{proxy_status, start_proxy, stop_proxy};
use kiro_account_lite_lib::proxy::session::drop_billing_header;
use kiro_account_lite_lib::proxy::usage_store::{
    flush_usage_result, is_usage_corrupt_locked, is_usage_dirty, last_usage_flush_error,
    reset_usage_runtime_for_test, schedule_usage_flush, set_usage_flush_retry_delay_ms_for_test,
    with_account_usage,
};
use kiro_account_lite_lib::store::aux::{
    aux_path, is_aux_corrupted, read_aux_checked, set_aux_field, AuxReadResult,
};
use kiro_account_lite_lib::store::{
    encrypt_store_bytes, encrypt_store_bytes_in_dir, export_local_key_hex_in_dir,
    export_local_key_to_path, flush_store, flush_store_result, get_account_data, get_backup_dir,
    get_proxy_config, get_store_path, import_local_key_bytes_in_dir, import_local_key_from_path,
    init_store_at, is_load_failed_locked, is_store_dirty, last_store_flush_error,
    reset_store_data, save_proxy_config, set_account_data, set_flush_retry_delay_ms_for_test,
    set_key_data, set_proxy_api_keys, set_settings, update_account_by_id,
};
use kiro_account_lite_lib::types::{
    next_backup_at, Account, AccountStoreData, BackupCycle, ExportBundle, ExportBundleFile,
    KeyGatewayData, ProxyAccountUsage, ProxyApiKey, ProxyKeyUsageRecord, XlsxColumn, XlsxSheet,
};
use kiro_account_lite_lib::ui::theme::parse_hex_color;
use kiro_account_lite_lib::utils::{now_ms, replace_file_via_backup, write_file_atomic_sync};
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
    // parse_backup now rejects malformed sections upfront with zero mutation.
    assert!(parse_backup(&serde_json::to_string(&bad_backup).unwrap()).is_err());
    assert!(apply_backup(&DataFile {
        format: "kiro-manager-lite-data".to_string(),
        schema_version: 1,
        app_version: String::new(),
        exported_at: 0,
        exported_at_text: String::new(),
        platform: String::new(),
        sections: bad_backup["sections"].as_object().unwrap().clone(),
        extra: Default::default(),
    })
    .is_err());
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

// N1: Locked store refuses auto-backup and never prunes existing valid backups.
#[tokio::test]
async fn n1_locked_store_refuses_backup_and_skips_prune() {
    let _g = GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = make_temp_dir("n1");
    let store_path = dir.join("kiro-account-lite.json");
    fs::write(&store_path, b"corrupt-ciphertext-bytes").unwrap();

    let bdir = dir.join("backups");
    fs::create_dir_all(&bdir).unwrap();
    for i in 1..=3 {
        fs::write(bdir.join(format!("auto-kiro-manager-lite-2026010{i}-000000.json")), b"valid").unwrap();
    }

    init_store_at(dir.clone());
    let _ = get_account_data();
    assert!(is_load_failed_locked());
    assert!(build_backup_result().is_err());

    let status = run_backup_now().await;
    assert!(status.last_error.is_some());
    let count = fs::read_dir(&bdir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with("auto-"))
        .count();
    assert_eq!(count, 3, "existing backups must not be pruned or replaced");

    let _ = fs::remove_dir_all(&dir);
}

// N2: ZIP and XLSX exports enforce 0600 permissions on Unix.
#[tokio::test]
async fn n2_zip_and_xlsx_exports_use_0600_permissions() {
    let dir = make_temp_dir("n2");
    let zip_path = dir.join("creds.zip");
    let xlsx_path = dir.join("creds.xlsx");

    let bundle = ExportBundle {
        files: vec![ExportBundleFile {
            name: "account.json".to_string(),
            content: r#"{"secret":"tok"}"#.to_string(),
        }],
    };
    export_zip_to_path(&bundle, &zip_path).await.unwrap();

    let sheet = XlsxSheet {
        name: "Accounts".to_string(),
        columns: vec![XlsxColumn {
            title: "Email".to_string(),
            width: Some(24.0),
            format: None,
            decimals: None,
        }],
        rows: vec![vec![json!("alice@example.com")]],
    };
    export_xlsx_to_path(&sheet, &xlsx_path).await.unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&zip_path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(&xlsx_path).unwrap().permissions().mode() & 0o777, 0o600);
    }

    let _ = fs::remove_dir_all(&dir);
}

// N3: reset_store_data serialized with flush_store_result never revives deleted credentials.
#[test]
fn n3_reset_store_data_does_not_revive_from_concurrent_flush() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    let _g = GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = make_temp_dir("n3");
    init_store_at(dir.clone());

    let stop = Arc::new(AtomicBool::new(false));
    let s1 = stop.clone();
    let writer = thread::spawn(move || {
        for i in 0..40 {
            if s1.load(Ordering::Relaxed) {
                break;
            }
            let mut acc = Account::default();
            acc.id = format!("revive-{i}");
            acc.email = format!("revive-{i}@example.com");
            set_account_data(AccountStoreData {
                version: 1,
                accounts: vec![acc],
                ..Default::default()
            });
            let _ = flush_store_result();
        }
    });

    for _ in 0..15 {
        reset_store_data();
        thread::yield_now();
    }
    stop.store(true, Ordering::Relaxed);
    writer.join().unwrap();

    // Final reset guarantees clean empty state and removed files.
    reset_store_data();
    let _ = flush_store_result();
    assert!(!get_store_path().exists(), "deleted store must not be revived after reset");
    assert!(get_account_data().accounts.is_empty());

    let _ = fs::remove_dir_all(&dir);
}

// N5: replace_file_via_backup preserves original target when moving tmp fails.
#[test]
fn n5_replace_file_via_backup_preserves_target_on_error() {
    let dir = make_temp_dir("n5");
    let target = dir.join("store.json");
    let tmp_ok = dir.join("store.tmp.ok");
    fs::write(&target, b"old-good").unwrap();
    fs::write(&tmp_ok, b"new-good").unwrap();
    replace_file_via_backup(&tmp_ok, &target).unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"new-good");

    // Non-existent tmp simulates second rename failure -> target must remain intact.
    let tmp_missing = dir.join("store.tmp.missing");
    assert!(replace_file_via_backup(&tmp_missing, &target).is_err());
    assert_eq!(fs::read(&target).unwrap(), b"new-good");

    let _ = fs::remove_dir_all(&dir);
}

// N7: by_model cardinality capped at 64 + _other; map_proxy_model rejects arbitrary suffixes.
#[test]
fn n7_by_model_cardinality_capped_and_model_regex_tightened() {
    let _g = GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = make_temp_dir("n7");
    init_store_at(dir.clone());
    reset_proxy_key_usage("k-n7");

    let now = now_ms();
    for i in 0..150usize {
        record_key_usage(
            "k-n7",
            ProxyKeyUsageRecord {
                at: now + i as i64,
                model: format!("arbitrary-client-model-{i}-{}", "x".repeat(120)),
                protocol: "anthropic".to_string(),
                ok: true,
                credits: 0.1,
                input_tokens: 1,
                output_tokens: 1,
                duration_ms: 1,
            },
        );
    }

    let u = proxy_key_usage("k-n7");
    assert_eq!(u.total.requests, 150);
    assert!(u.by_model.len() <= 65, "by_model must be bounded, got {}", u.by_model.len());
    assert!(u.by_model.contains_key("_other"));
    assert!(u.by_model.keys().all(|k| k.chars().count() <= 96));

    let mapped_bad = map_proxy_model("claude-sonnet-4-evil-garbage", "claude-sonnet-4.5", None);
    assert!(mapped_bad.fallback, "arbitrary claude suffix must fall back");
    let mapped_good = map_proxy_model("claude-sonnet-4-20250514", "claude-sonnet-4.5", None);
    assert!(!mapped_good.fallback);

    let _ = fs::remove_dir_all(&dir);
}

// N11: KMLR2 recovery key export, missing-key lock, wrong-key rejection, and restore flow.
#[test]
fn n11_recovery_key_export_restore_and_mismatch_rejection() {
    let _g = GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = make_temp_dir("n11");
    init_store_at(dir.clone());

    let mut acc = Account::default();
    acc.id = "k-acc".to_string();
    acc.email = "recover@example.com".to_string();
    set_account_data(AccountStoreData {
        version: 1,
        accounts: vec![acc],
        ..Default::default()
    });
    flush_store_result().unwrap();

    let key_backup = dir.join("recovery.key");
    export_local_key_to_path(&key_backup).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&key_backup).unwrap().permissions().mode() & 0o777, 0o600);
    }

    // Wrong key must be rejected on an active unlocked KMLR2 store.
    let wrong_hex = "00".repeat(32);
    assert!(import_local_key_bytes_in_dir(&dir, wrong_hex.as_bytes()).is_err());
    assert_eq!(export_local_key_hex_in_dir(&dir).unwrap().trim(), fs::read_to_string(&key_backup).unwrap().trim());

    // Remove .store.key -> reload locks store -> wrong key rejected -> real key restores.
    fs::remove_file(dir.join(".store.key")).unwrap();
    init_store_at(dir.clone());
    assert!(get_account_data().accounts.is_empty());
    assert!(is_load_failed_locked());

    let wrong_path = dir.join("wrong.key");
    fs::write(&wrong_path, wrong_hex.as_bytes()).unwrap();
    assert!(import_local_key_from_path(&wrong_path).is_err());
    assert!(is_load_failed_locked());

    import_local_key_from_path(&key_backup).unwrap();
    assert!(!is_load_failed_locked());
    assert_eq!(get_account_data().accounts[0].email, "recover@example.com");

    let _ = fs::remove_dir_all(&dir);
}

// R1: settings/proxyConfig single-field corruption and non-NotFound read error lock the store;
// valid legacy fields remain unlocked.
#[test]
fn r1_settings_proxy_field_corruption_and_read_error_lock() {
    let _g = GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // 1) Corrupt settings.backupKeep engages lock.
    let d1 = make_temp_dir("r1-settings");
    let bad_s = json!({ "accountData": { "version": 1, "accounts": [] }, "settings": { "backupKeep": "bad" } });
    fs::write(
        d1.join("kiro-account-lite.json"),
        encrypt_store_bytes(&serde_json::to_vec(&bad_s).unwrap()).unwrap(),
    )
    .unwrap();
    init_store_at(d1.clone());
    let _ = get_account_data();
    assert!(is_load_failed_locked());
    let _ = fs::remove_dir_all(&d1);

    // 2) Corrupt proxyConfig.port engages lock.
    let d2 = make_temp_dir("r1-proxy");
    let bad_p = json!({ "accountData": { "version": 1, "accounts": [] }, "proxyConfig": { "port": "not-a-port" } });
    fs::write(
        d2.join("kiro-account-lite.json"),
        encrypt_store_bytes(&serde_json::to_vec(&bad_p).unwrap()).unwrap(),
    )
    .unwrap();
    init_store_at(d2.clone());
    let _ = get_account_data();
    assert!(is_load_failed_locked());
    let _ = fs::remove_dir_all(&d2);

    // 3) Non-NotFound read error (directory at store path) engages lock.
    let d3 = make_temp_dir("r1-read-err");
    fs::create_dir_all(d3.join("kiro-account-lite.json")).unwrap();
    init_store_at(d3.clone());
    let _ = get_account_data();
    assert!(is_load_failed_locked());
    let _ = fs::remove_dir_all(&d3);

    // 4) Valid legacy fields stay unlocked.
    let d4 = make_temp_dir("r1-legacy-ok");
    let ok = json!({
        "accountData": { "version": 1, "accounts": [] },
        "settings": { "darkMode": true, "primaryColor": "#7c3aed" },
        "proxyConfig": { "payloadLimitKB": 1024, "accountId": "a1", "poolIds": ["p1", "p2"] }
    });
    fs::write(
        d4.join("kiro-account-lite.json"),
        encrypt_store_bytes(&serde_json::to_vec(&ok).unwrap()).unwrap(),
    )
    .unwrap();
    init_store_at(d4.clone());
    let _ = get_account_data();
    assert!(!is_load_failed_locked());
    assert_eq!(get_proxy_config().payload_limit_kb, 1024);
    let _ = fs::remove_dir_all(&d4);
}

// R2: Failed scheduled flush clears flush_scheduled and automatically retries until disk is writable.
#[tokio::test]
async fn r2_failed_scheduled_flush_auto_retries() {
    let _g = GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = make_temp_dir("r2");
    set_flush_retry_delay_ms_for_test(60);
    init_store_at(dir.clone());
    let _ = get_account_data(); // ensure initial load before blocking store path

    let store_file = get_store_path();
    fs::create_dir_all(&store_file).unwrap();

    let mut acc = Account::default();
    acc.id = "retry-me".to_string();
    acc.email = "retry@example.com".to_string();
    set_account_data(AccountStoreData {
        version: 1,
        accounts: vec![acc],
        ..Default::default()
    });

    // Wait for first scheduled flush (300ms) to fail.
    let mut saw_error = false;
    for _ in 0..25 {
        if last_store_flush_error().is_some() {
            saw_error = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(saw_error, "scheduled flush must record error on blocked path");
    assert!(is_store_dirty());

    // Unblock disk and confirm automatic retry clears dirty without any manual flush call.
    fs::remove_dir(&store_file).unwrap();
    let mut auto_recovered = false;
    for _ in 0..30 {
        if !is_store_dirty() && last_store_flush_error().is_none() {
            auto_recovered = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    set_flush_retry_delay_ms_for_test(3_000);
    assert!(auto_recovered, "failed scheduled flush must auto-retry and succeed");
    assert!(store_file.is_file());

    let _ = fs::remove_dir_all(&dir);
}

// R3: apply_backup rejects bad container shapes, refuses locked store, and rolls back main store on aux error.
#[test]
fn r3_apply_backup_rejects_bad_shapes_and_rolls_back_on_aux_error() {
    let _g = GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = make_temp_dir("r3");
    init_store_at(dir.clone());

    let mut orig = Account::default();
    orig.id = "keep-me".to_string();
    orig.email = "keep@example.com".to_string();
    set_account_data(AccountStoreData {
        version: 1,
        accounts: vec![orig],
        ..Default::default()
    });
    flush_store_result().unwrap();

    let bad_sections = [
        json!({ "accounts": "bad" }),
        json!({ "apiKeys": { "keys": {} } }),
        json!({ "accountUsageHistory": [] }),
        json!({ "proxyApiKeys": { "keys": "bad" } }),
    ];
    for sections in bad_sections {
        let doc = json!({
            "format": "kiro-manager-lite-data",
            "schemaVersion": 1,
            "sections": sections
        });
        assert!(parse_backup(&serde_json::to_string(&doc).unwrap()).is_err());
        let file = DataFile {
            format: "kiro-manager-lite-data".to_string(),
            schema_version: 1,
            app_version: String::new(),
            exported_at: 0,
            exported_at_text: String::new(),
            platform: String::new(),
            sections: sections.as_object().unwrap().clone(),
            extra: Default::default(),
        };
        assert!(apply_backup(&file).is_err());
    }
    assert_eq!(get_account_data().accounts[0].id, "keep-me");

    // Simulate aux write failure by making kiro-usage-history.json a directory.
    let hist_path = aux_path("kiro-usage-history");
    fs::create_dir_all(&hist_path).unwrap();
    let rollback_doc = json!({
        "format": "kiro-manager-lite-data",
        "schemaVersion": 1,
        "sections": {
            "accounts": {
                "accounts": [{
                    "id": "should-rollback",
                    "email": "rb@example.com",
                    "credentials": { "accessToken": "a", "refreshToken": "r", "expiresAt": 1 }
                }]
            },
            "accountUsageHistory": { "u1": [] }
        }
    });
    let parsed_rb = parse_backup(&serde_json::to_string(&rollback_doc).unwrap()).unwrap();
    assert!(apply_backup(&parsed_rb).is_err());
    assert_eq!(get_account_data().accounts[0].id, "keep-me");

    let _ = fs::remove_dir_all(&dir);
}

// R4: Concurrent update_account_by_id across 8 accounts loses zero updates.
#[test]
fn r4_concurrent_update_account_by_id_no_lost_updates() {
    let _g = GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = make_temp_dir("r4");
    init_store_at(dir.clone());

    let accounts: Vec<Account> = (0..8)
        .map(|i| {
            let mut a = Account::default();
            a.id = format!("acc-{i}");
            a.email = format!("u{i}@example.com");
            a
        })
        .collect();
    set_account_data(AccountStoreData {
        version: 1,
        accounts,
        ..Default::default()
    });

    let mut handles = Vec::new();
    for i in 0..8 {
        handles.push(thread::spawn(move || {
            let id = format!("acc-{i}");
            let tok = format!("tok-{i}");
            let updated = update_account_by_id(&id, |a| {
                a.credentials.access_token = tok;
            });
            assert!(updated.is_some());
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    let final_data = get_account_data();
    for i in 0..8 {
        let a = final_data.accounts.iter().find(|a| a.id == format!("acc-{i}")).unwrap();
        assert_eq!(a.credentials.access_token, format!("tok-{i}"));
    }

    let _ = fs::remove_dir_all(&dir);
}

// R6: usage_store inner field corruption engages corrupt lock; failed scheduled flush auto-retries.
#[tokio::test]
async fn r6_usage_store_inner_corruption_locks_and_flush_retries() {
    let _g = GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // 1) Corrupt inner "accounts" field engages corrupt_locked and refuses overwrite.
    let d1 = make_temp_dir("r6-corrupt");
    init_store_at(d1.clone());
    reset_usage_runtime_for_test();
    let usage_path = aux_path("kiro-proxy-usage");
    let bad = br#"{"accounts":"not-an-array","keys":{}}"#;
    fs::write(&usage_path, bad).unwrap();
    with_account_usage(|list| {
        list.push(ProxyAccountUsage {
            account_id: "x".to_string(),
            email: "x@example.com".to_string(),
            requests: 1,
            failed: 0,
            credits: 1.0,
            last_used_at: now_ms(),
            input_tokens: None,
            output_tokens: None,
            total_response_ms: None,
        });
    });
    assert!(is_usage_corrupt_locked());
    assert!(is_aux_corrupted("kiro-proxy-usage"));
    assert!(flush_usage_result().is_err());
    assert_eq!(fs::read(&usage_path).unwrap(), bad);
    let _ = fs::remove_dir_all(&d1);

    // 2) Failed scheduled flush auto-retries once unblocked.
    let d2 = make_temp_dir("r6-retry");
    init_store_at(d2.clone());
    set_usage_flush_retry_delay_ms_for_test(60);
    reset_usage_runtime_for_test();
    let up2 = aux_path("kiro-proxy-usage");
    with_account_usage(|_| {}); // ensure clean initial load before blocking file path
    let _ = fs::remove_file(&up2);
    fs::create_dir_all(&up2).unwrap();
    with_account_usage(|list| {
        list.push(ProxyAccountUsage {
            account_id: "ok".to_string(),
            email: "ok@example.com".to_string(),
            requests: 2,
            failed: 0,
            credits: 3.0,
            last_used_at: now_ms(),
            input_tokens: None,
            output_tokens: None,
            total_response_ms: None,
        });
    });
    schedule_usage_flush();

    let mut saw_err = false;
    for _ in 0..45 {
        if last_usage_flush_error().is_some() {
            saw_err = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(saw_err);
    assert!(is_usage_dirty());

    fs::remove_dir(&up2).unwrap();
    let mut recovered = false;
    for _ in 0..30 {
        if !is_usage_dirty() && last_usage_flush_error().is_none() {
            recovered = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    set_usage_flush_retry_delay_ms_for_test(3_000);
    assert!(recovered, "usage_store scheduled flush must auto-retry and succeed");
    assert!(up2.is_file());

    let _ = fs::remove_dir_all(&d2);
}

// R7: normalize_stop_reason preserves truncation & Responses items are marked incomplete.
#[test]
fn r7_normalize_stop_reason_and_responses_incomplete_items() {
    assert_eq!(normalize_stop_reason("max_output_tokens", false), "max_tokens");
    assert_eq!(normalize_stop_reason("max_tokens", true), "max_tokens");
    assert_eq!(normalize_stop_reason("end_turn", true), "tool_use");

    let usage = StreamUsage {
        input_tokens: 10,
        output_tokens: 50,
    };
    let tool = StreamToolCall {
        tool_use_id: "call_1".to_string(),
        name: "run_cmd".to_string(),
        input: serde_json::json!({ "cmd": "ls" }).as_object().unwrap().clone(),
    };
    let truncated = CollectedResult {
        search_blocks: Vec::new(),
        text: "half".to_string(),
        thinking: String::new(),
        tool_calls: vec![tool.clone()],
        stop_reason: "max_tokens".to_string(),
        usage: usage.clone(),
    };
    let resp = build_responses_response("gpt-5", &truncated, None);
    assert_eq!(resp["status"], "incomplete");
    for item in resp["output"].as_array().unwrap() {
        assert_eq!(item["status"], "incomplete");
    }
    let fn_item = resp["output"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["type"] == "function_call")
        .unwrap();
    assert_eq!(fn_item["arguments"].as_str().unwrap(), r#"{"cmd":"ls"}"#);

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut writer = ResponsesSseState::new(tx, "gpt-5".to_string(), None);
    writer.start();
    writer.text("half");
    writer.tool_call(&tool);
    writer.finish("max_tokens", &usage);
    let mut out = String::new();
    while let Ok(chunk) = rx.try_recv() {
        out.push_str(&String::from_utf8_lossy(&chunk));
    }
    assert!(out.contains("response.incomplete"));
    assert!(out.contains(r#""status":"incomplete""#));
}

// R8: OS-backed single-instance lock contention, slow primary safety, and legacy lock handling.
#[test]
fn r8_single_instance_flock_contention_and_legacy_lock() {
    let dir = make_temp_dir("r8");

    // 1) Concurrent acquisition yields exactly 1 winner and leaves .instance.lock intact.
    let mut handles = Vec::new();
    for _ in 0..6 {
        let d = dir.clone();
        handles.push(thread::spawn(move || try_acquire_single_instance_in_dir(&d, "SHOW")));
    }
    let mut winners = Vec::new();
    for h in handles {
        if let Some(g) = h.join().unwrap().unwrap() {
            winners.push(g);
        }
    }
    assert_eq!(winners.len(), 1);
    let winner_lock = fs::read_to_string(dir.join(".instance.lock")).unwrap();
    assert!(!winner_lock.trim().is_empty());

    // 2) While winner holds guard, another caller never deletes or replaces its lock.
    let second = try_acquire_single_instance_in_dir(&dir, "SHOW").unwrap();
    assert!(second.is_none());
    assert_eq!(fs::read_to_string(dir.join(".instance.lock")).unwrap(), winner_lock);
    drop(winners);

    // 3) Live legacy loopback address-only lock returns None; stale legacy lock is replaced.
    let legacy_dir = make_temp_dir("r8-legacy");
    let live_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let live_addr = live_listener.local_addr().unwrap();
    let legacy_srv = thread::spawn(move || {
        if let Ok((mut s, _)) = live_listener.accept() {
            let mut buf = [0u8; 64];
            let _ = s.read(&mut buf);
        }
    });
    fs::write(legacy_dir.join(".instance.lock"), format!("{live_addr}\n")).unwrap();
    assert!(try_acquire_single_instance_in_dir(&legacy_dir, "SHOW").unwrap().is_none());
    let _ = legacy_srv.join();

    // After legacy listener closes, lock is stale and can be replaced cleanly.
    let replaced = try_acquire_single_instance_in_dir(&legacy_dir, "SHOW").unwrap();
    assert!(replaced.is_some());
    drop(replaced);

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&legacy_dir);
}
