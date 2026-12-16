use kiro_account_lite_lib::store::{
    decrypt_store_bytes, encrypt_store_bytes, flush_store, get_account_data, get_key_data,
    get_proxy_api_keys, get_store_path, init_store_at, is_load_failed_locked,
    parse_schema_resilient, set_account_data, set_key_data, PRE_RUST_STORE_COPY,
};
use kiro_account_lite_lib::types::{Account, KeyEntry};
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;

fn make_temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "kiro-test-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn encrypt_decrypt_roundtrip_and_resilient_parse() {
    let payload = json!({
        "accountData": {
            "version": 1,
            "accounts": [{
                "id": "acc-1",
                "email": "user@example.com",
                "idp": "BuilderId",
                "status": "active",
                "createdAt": 1700000000000i64,
                "credentials": {
                    "accessToken": "tok-a",
                    "refreshToken": "tok-r",
                    "expiresAt": 1700003600000i64
                }
            }],
            "activeAccountId": "acc-1",
            "groups": []
        },
        "keyData": {
            "enabled": false,
            "ports": { "krs": 54321, "cps": 54322 },
            "keys": [{
                "id": "key-1",
                "key": "ksk_test",
                "region": "us-east-1",
                "createdAt": 1700000000000i64
            }],
            "groups": [],
            "fetchEnabled": true,
            "fetchSources": ["https://example.invalid/feed"]
        },
        "proxyUsage": "corrupted-non-array-section",
        "customTopLevelKey": { "keep": 42 }
    });

    let serialized = serde_json::to_vec(&payload).unwrap();
    let encrypted = encrypt_store_bytes(&serialized).unwrap();
    assert_eq!(encrypted[16], b':', "must use conf v16 iv:ciphertext framing");

    let decrypted = decrypt_store_bytes(&encrypted).unwrap();
    let parsed = parse_schema_resilient(&decrypted).unwrap();

    assert_eq!(parsed.account_data.accounts.len(), 1);
    assert_eq!(parsed.account_data.accounts[0].id, "acc-1");
    assert_eq!(
        parsed.account_data.active_account_id.as_deref(),
        Some("acc-1")
    );
    assert_eq!(parsed.key_data.keys.len(), 1);
    assert_eq!(parsed.key_data.keys[0].id, "key-1");
    assert_eq!(
        parsed.key_data.extra.get("fetchEnabled"),
        Some(&Value::Bool(true))
    );
    assert!(parsed.proxy_usage.is_none(), "corrupt optional section degrades cleanly");
    assert_eq!(
        parsed.extra.get("customTopLevelKey").and_then(|v| v.get("keep")).and_then(|v| v.as_i64()),
        Some(42)
    );
    assert!(decrypt_store_bytes(b"not-valid-ciphertext").is_err());
}

#[test]
fn store_creates_pre_rust_backup_before_first_write() {
    let dir = make_temp_dir("pre-rust");
    let store_file = dir.join("kiro-account-lite.json");

    let seed = json!({
        "accountData": {
            "version": 1,
            "accounts": [{
                "id": "seed-acc",
                "email": "seed@example.com",
                "credentials": { "accessToken": "a", "refreshToken": "r", "expiresAt": 1 }
            }],
            "groups": []
        },
        "keyData": {
            "keys": [{ "id": "seed-key", "key": "k-seed", "region": "us-east-1" }],
            "groups": []
        }
    });
    let orig_bytes = encrypt_store_bytes(&serde_json::to_vec(&seed).unwrap()).unwrap();
    fs::write(&store_file, &orig_bytes).unwrap();

    init_store_at(dir.clone());
    assert!(!is_load_failed_locked());

    let mut acc_data = get_account_data();
    assert_eq!(acc_data.accounts.len(), 1);
    let mut new_acc = Account::default();
    new_acc.id = "added-acc".to_string();
    new_acc.email = "added@example.com".to_string();
    acc_data.accounts.push(new_acc);
    set_account_data(acc_data);

    let mut key_data = get_key_data();
    assert_eq!(key_data.keys.len(), 1);
    let mut new_key = KeyEntry::default();
    new_key.id = "added-key".to_string();
    new_key.key = "k-added".to_string();
    key_data.keys.push(new_key);
    set_key_data(key_data);

    flush_store();

    let pre_rust_path = dir.join(format!("{PRE_RUST_STORE_COPY}.json"));
    assert!(pre_rust_path.exists(), "pre-rust backup must exist after first write");
    assert_eq!(fs::read(&pre_rust_path).unwrap(), orig_bytes);

    init_store_at(dir.clone());
    assert_eq!(get_account_data().accounts.len(), 2);
    assert_eq!(get_key_data().keys.len(), 2);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
#[ignore]
fn real_store_env_roundtrip() {
    let dir_str = std::env::var("KIRO_LITE_DATA_DIR")
        .expect("KIRO_LITE_DATA_DIR must be set for real_store_env_roundtrip");
    let dir = PathBuf::from(&dir_str);
    assert!(
        !dir_str.contains("Application Support"),
        "Refusing to run against live Application Support dir; copy to temp dir first"
    );

    init_store_at(dir.clone());
    assert!(!is_load_failed_locked(), "Failed to decrypt/parse store");

    let acc_data = get_account_data();
    let key_data = get_key_data();
    let proxy_keys = get_proxy_api_keys();

    set_account_data(acc_data.clone());
    flush_store();

    let pre_rust = dir.join(format!("{PRE_RUST_STORE_COPY}.json"));
    let pre_rust_created = pre_rust.exists();
    assert!(pre_rust_created, "kiro-account-lite.pre-rust.json must be created");
    assert!(get_store_path().exists());

    let summary = json!({
        "accounts": acc_data.accounts.len(),
        "keys": key_data.keys.len(),
        "proxyKeys": proxy_keys.len(),
        "activeAccountIdPresent": acc_data.active_account_id.as_ref().map(|s| !s.is_empty()).unwrap_or(false),
        "preRustCreated": pre_rust_created
    });
    println!("REAL_STORE_SUMMARY={summary}");
}
