use crate::store::get_data_dir;
use crate::utils::write_file_atomic_sync;
use serde::{de::DeserializeOwned, Serialize};
use serde_json::Value;
use std::path::PathBuf;

pub fn aux_path(name: &str) -> PathBuf {
    get_data_dir().join(format!("{name}.json"))
}

pub fn read_aux_value(name: &str) -> Value {
    let path = aux_path(name);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Value::Object(serde_json::Map::new());
    };
    let clean = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    serde_json::from_str(clean).unwrap_or_else(|_| Value::Object(serde_json::Map::new()))
}

pub fn read_aux_field<T: DeserializeOwned>(name: &str, key: &str) -> Option<T> {
    let root = read_aux_value(name);
    let val = root.get(key)?;
    serde_json::from_value(val.clone()).ok()
}

pub fn write_aux_value(name: &str, value: &Value) {
    let path = aux_path(name);
    if let Ok(text) = serde_json::to_string_pretty(value) {
        let _ = write_file_atomic_sync(&path, text.as_bytes());
    }
}

pub fn set_aux_field<T: Serialize>(name: &str, key: &str, value: &T) {
    let mut root = read_aux_value(name);
    if !root.is_object() {
        root = Value::Object(serde_json::Map::new());
    }
    if let (Some(map), Ok(v)) = (root.as_object_mut(), serde_json::to_value(value)) {
        map.insert(key.to_string(), v);
        write_aux_value(name, &root);
    }
}

pub fn clear_aux_store(name: &str) {
    let path = aux_path(name);
    if path.exists() {
        let _ = std::fs::remove_file(&path);
    }
}
