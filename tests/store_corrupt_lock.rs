use kiro_account_lite_lib::store::{
    flush_store, get_account_data, init_store_at, is_load_failed_locked, set_settings,
};
use serde_json::json;
use std::fs;

#[test]
fn corrupt_store_locks_writes_and_preserves_disk_file() {
    let dir = std::env::temp_dir().join(format!(
        "kiro-test-corrupt-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();

    let store_path = dir.join("kiro-account-lite.json");
    let sentinel = b"1234567890123456:corrupt-ciphertext-payload";
    fs::write(&store_path, sentinel).unwrap();

    init_store_at(dir.clone());
    let loaded = get_account_data();
    assert!(loaded.accounts.is_empty());
    assert!(
        is_load_failed_locked(),
        "corrupt store must engage load_failed_lock"
    );

    let _ = set_settings(json!({ "trayEnabled": false }));
    flush_store();

    let after = fs::read(&store_path).unwrap();
    assert_eq!(
        after, sentinel,
        "load_failed_lock must prevent overwriting the store file on disk"
    );

    let _ = fs::remove_dir_all(&dir);
}
