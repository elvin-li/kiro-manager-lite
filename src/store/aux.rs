use crate::logging::log;
use crate::store::get_data_dir;
use crate::utils::write_file_atomic_sync_with_mode;
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

static AUX_LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
static CORRUPTED_AUX: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();

#[derive(Debug, Clone)]
pub enum AuxReadResult {
    Missing,
    Ok(Value),
    Corrupt(String),
}

pub fn aux_path(name: &str) -> PathBuf {
    get_data_dir().join(format!("{name}.json"))
}

fn lock_key(path: &Path) -> PathBuf {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let canon_parent = std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
    match path.file_name() {
        Some(n) => canon_parent.join(n),
        None => path.to_path_buf(),
    }
}

fn aux_mutex(path: &Path) -> Arc<Mutex<()>> {
    let key = lock_key(path);
    let map = AUX_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .entry(key)
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

fn corrupted_set() -> &'static Mutex<HashSet<PathBuf>> {
    CORRUPTED_AUX.get_or_init(|| Mutex::new(HashSet::new()))
}

fn mark_corrupted(key: &Path) {
    corrupted_set()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key.to_path_buf());
}

fn clear_corrupted(key: &Path) {
    corrupted_set()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(key);
}

fn is_key_corrupted(key: &Path) -> bool {
    corrupted_set()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(key)
}

pub fn is_aux_corrupted(name: &str) -> bool {
    let key = lock_key(&aux_path(name));
    is_key_corrupted(&key)
}

pub fn mark_aux_corrupted(name: &str) {
    let path = aux_path(name);
    let key = lock_key(&path);
    let lock = aux_mutex(&path);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    mark_corrupted(&key);
}

pub fn restore_aux_raw_bytes(name: &str, previous: Option<&[u8]>) -> Result<(), String> {
    let path = aux_path(name);
    let key = lock_key(&path);
    let lock = aux_mutex(&path);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    match previous {
        Some(bytes) => {
            write_file_atomic_sync_with_mode(&path, bytes, Some(0o600))
                .map_err(|e| e.to_string())?;
            let _ = read_aux_checked_unlocked(&path, &key, name);
        }
        None => {
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.to_string()),
            }
            clear_corrupted(&key);
        }
    }
    Ok(())
}

fn read_aux_checked_unlocked(path: &Path, key: &Path, name: &str) -> AuxReadResult {
    let raw = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            clear_corrupted(key);
            return AuxReadResult::Missing;
        }
        Err(e) => {
            let msg = format!("读取辅助库 {name} 失败: {e}");
            log("error", &format!("[AuxStore] {msg}"));
            mark_corrupted(key);
            return AuxReadResult::Corrupt(msg);
        }
    };
    let clean = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    if clean.trim().is_empty() {
        let msg = format!("辅助库 {name} 内容为空，已锁定只读防止覆盖");
        log("error", &format!("[AuxStore] {msg}"));
        mark_corrupted(key);
        return AuxReadResult::Corrupt(msg);
    }
    match serde_json::from_str::<Value>(clean) {
        Ok(val) if val.is_object() => {
            clear_corrupted(key);
            AuxReadResult::Ok(val)
        }
        Ok(_) => {
            let msg = format!("辅助库 {name} 根节点不是 JSON 对象，已锁定只读防止覆盖");
            log("error", &format!("[AuxStore] {msg}"));
            mark_corrupted(key);
            AuxReadResult::Corrupt(msg)
        }
        Err(e) => {
            let msg = format!("解析辅助库 {name} JSON 失败，已锁定只读防止覆盖: {e}");
            log("error", &format!("[AuxStore] {msg}"));
            mark_corrupted(key);
            AuxReadResult::Corrupt(msg)
        }
    }
}

pub fn read_aux_checked(name: &str) -> AuxReadResult {
    let path = aux_path(name);
    let key = lock_key(&path);
    let lock = aux_mutex(&path);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    read_aux_checked_unlocked(&path, &key, name)
}

pub fn read_aux_value(name: &str) -> Value {
    match read_aux_checked(name) {
        AuxReadResult::Ok(val) => val,
        AuxReadResult::Missing | AuxReadResult::Corrupt(_) => Value::Object(Map::new()),
    }
}

pub fn read_aux_field<T: DeserializeOwned>(name: &str, key: &str) -> Option<T> {
    let root = read_aux_value(name);
    let val = root.get(key)?;
    serde_json::from_value(val.clone()).ok()
}

pub fn write_aux_value_result(name: &str, value: &Value) -> Result<(), String> {
    let path = aux_path(name);
    let key = lock_key(&path);
    let lock = aux_mutex(&path);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    if is_key_corrupted(&key) {
        return Err(format!("辅助库 {name} 已损坏并锁定为只读，拒绝覆盖"));
    }
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    write_file_atomic_sync_with_mode(&path, text.as_bytes(), Some(0o600))
        .map_err(|e| e.to_string())
}

pub fn write_aux_value(name: &str, value: &Value) {
    if let Err(e) = write_aux_value_result(name, value) {
        log("error", &format!("[AuxStore] 写入 {name} 失败: {e}"));
    }
}

pub fn update_aux_object<F>(name: &str, f: F) -> Result<(), String>
where
    F: FnOnce(&mut Map<String, Value>),
{
    let path = aux_path(name);
    let key = lock_key(&path);
    let lock = aux_mutex(&path);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut root = match read_aux_checked_unlocked(&path, &key, name) {
        AuxReadResult::Missing => Value::Object(Map::new()),
        AuxReadResult::Ok(val) => val,
        AuxReadResult::Corrupt(err) => return Err(err),
    };
    let map = root
        .as_object_mut()
        .ok_or_else(|| format!("辅助库 {name} 根节点不是对象"))?;
    f(map);
    let text = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?;
    write_file_atomic_sync_with_mode(&path, text.as_bytes(), Some(0o600))
        .map_err(|e| e.to_string())
}

pub fn set_aux_field<T: Serialize>(name: &str, field: &str, value: &T) {
    let Ok(v) = serde_json::to_value(value) else {
        return;
    };
    if let Err(e) = update_aux_object(name, |map| {
        map.insert(field.to_string(), v);
    }) {
        log(
            "error",
            &format!("[AuxStore] 更新 {name}.{field} 失败: {e}"),
        );
    }
}

pub fn clear_aux_store(name: &str) {
    let path = aux_path(name);
    let key = lock_key(&path);
    let lock = aux_mutex(&path);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    if path.exists() {
        let _ = std::fs::remove_file(&path);
    }
    clear_corrupted(&key);
}
