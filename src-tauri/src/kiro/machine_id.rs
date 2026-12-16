use crate::kiro::process::{close_kiro_ide, is_kiro_running, open_kiro_ide};
use crate::kiro::settings::kiro_user_data_dir;
use crate::store::{get_machine_id_backup, set_machine_id_backup};
use crate::types::{
    MachineIdActionResult, MachineIdBackup, MachineIdLocation, MachineIdSnapshot, MachineIdStatus,
};
use crate::utils::{now_ms, read_text_if_exists, write_file_atomic};
use rand::RngCore;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use uuid::Uuid;

const STORAGE_KEY_MACHINE_ID: &str = "telemetry.machineId";
const STORAGE_KEY_DEV_DEVICE_ID: &str = "telemetry.devDeviceId";
const STORAGE_KEY_SQM_ID: &str = "telemetry.sqmId";
const SERVICE_MACHINE_ID_KEY: &str = "storage.serviceMachineId";
const WIN_DEVICE_ID_KEY: &str = "HKCU\\SOFTWARE\\Microsoft\\DeveloperTools";
const WIN_DEVICE_ID_VALUE: &str = "deviceid";

fn global_storage_dir() -> PathBuf {
    kiro_user_data_dir().join("User").join("globalStorage")
}

fn storage_json_path() -> PathBuf {
    global_storage_dir().join("storage.json")
}

fn state_db_path() -> PathBuf {
    global_storage_dir().join("state.vscdb")
}

fn machine_id_file_path() -> PathBuf {
    kiro_user_data_dir().join("machineid")
}

fn shared_device_id_file() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        None
    }
    #[cfg(target_os = "macos")]
    {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        Some(
            home.join("Library")
                .join("Application Support")
                .join("Microsoft")
                .join("DeveloperTools")
                .join("deviceid"),
        )
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        let cache = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".cache"));
        Some(
            cache
                .join("Microsoft")
                .join("DeveloperTools")
                .join("deviceid"),
        )
    }
}

fn locations() -> Vec<MachineIdLocation> {
    let storage = storage_json_path().to_string_lossy().into_owned();
    let shared_path = shared_device_id_file()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| format!("{WIN_DEVICE_ID_KEY}\\{WIN_DEVICE_ID_VALUE}"));
    vec![
        MachineIdLocation {
            field: "machineId".to_string(),
            label: "telemetry.machineId".to_string(),
            path: storage.clone(),
        },
        MachineIdLocation {
            field: "devDeviceId".to_string(),
            label: "telemetry.devDeviceId".to_string(),
            path: storage.clone(),
        },
        MachineIdLocation {
            field: "sqmId".to_string(),
            label: "telemetry.sqmId".to_string(),
            path: storage,
        },
        MachineIdLocation {
            field: "machineIdFile".to_string(),
            label: "machineid".to_string(),
            path: machine_id_file_path().to_string_lossy().into_owned(),
        },
        MachineIdLocation {
            field: "serviceMachineId".to_string(),
            label: "storage.serviceMachineId".to_string(),
            path: state_db_path().to_string_lossy().into_owned(),
        },
        MachineIdLocation {
            field: "sharedDeviceId".to_string(),
            label: "共享 deviceid".to_string(),
            path: shared_path,
        },
    ]
}

async fn write_or_remove(file: &PathBuf, value: Option<&str>) -> Result<(), String> {
    match value {
        None => {
            match tokio::fs::remove_file(file).await {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e.to_string()),
            }
        }
        Some(val) => write_file_atomic(file, val.as_bytes(), None)
            .await
            .map_err(|e| e.to_string()),
    }
}

async fn read_storage_json() -> Result<Option<Map<String, Value>>, String> {
    let text = read_text_if_exists(&storage_json_path())
        .await
        .map_err(|e| e.to_string())?;
    let Some(raw) = text else {
        return Ok(None);
    };
    if raw.trim().is_empty() {
        return Ok(None);
    }
    let clean = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    match serde_json::from_str::<Value>(clean) {
        Ok(Value::Object(map)) => Ok(Some(map)),
        Ok(_) => Ok(None),
        Err(_) => Err("storage.json 不是合法的 JSON，已停止写入，请先检查该文件".to_string()),
    }
}

async fn write_storage_ids(ids: &MachineIdSnapshot) -> Result<(), String> {
    let mut data = read_storage_json().await?.unwrap_or_default();
    let pairs = [
        (STORAGE_KEY_MACHINE_ID, ids.machine_id.as_deref()),
        (STORAGE_KEY_DEV_DEVICE_ID, ids.dev_device_id.as_deref()),
        (STORAGE_KEY_SQM_ID, ids.sqm_id.as_deref()),
    ];
    for (key, val) in pairs {
        match val {
            Some(v) => {
                data.insert(key.to_string(), Value::String(v.to_string()));
            }
            None => {
                data.remove(key);
            }
        }
    }
    let json = serde_json::to_string_pretty(&data).map_err(|e| e.to_string())?;
    // 4-space indent matching VS Code
    let formatted = indent_4_spaces(&json);
    write_file_atomic(&storage_json_path(), formatted.as_bytes(), None)
        .await
        .map_err(|e| e.to_string())
}

fn indent_4_spaces(pretty_2: &str) -> String {
    let mut out = String::with_capacity(pretty_2.len() + 64);
    for (idx, line) in pretty_2.lines().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let spaces = line.bytes().take_while(|&b| b == b' ').count();
        for _ in 0..spaces {
            out.push_str("  ");
        }
        out.push_str(&line[spaces..]);
    }
    out
}

fn read_service_machine_id() -> Option<String> {
    let file = state_db_path();
    if !file.exists() {
        return None;
    }
    let conn = Connection::open_with_flags(&file, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    let _ = conn.busy_timeout(std::time::Duration::from_millis(5000));
    conn.query_row(
        "SELECT value FROM ItemTable WHERE key = ?1",
        [SERVICE_MACHINE_ID_KEY],
        |row| row.get::<_, String>(0),
    )
    .ok()
}

fn write_service_machine_id(value: Option<&str>) -> Result<(), String> {
    let file = state_db_path();
    if !file.exists() {
        return Ok(());
    }
    let conn = Connection::open_with_flags(&file, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|e| e.to_string())?;
    let _ = conn.busy_timeout(std::time::Duration::from_millis(5000));
    match value {
        None => {
            conn.execute(
                "DELETE FROM ItemTable WHERE key = ?1",
                [SERVICE_MACHINE_ID_KEY],
            )
            .map_err(|e| e.to_string())?;
        }
        Some(v) => {
            conn.execute(
                "INSERT OR REPLACE INTO ItemTable (key, value) VALUES (?1, ?2)",
                [SERVICE_MACHINE_ID_KEY, v],
            )
            .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

async fn read_shared_device_id() -> Option<String> {
    if let Some(file) = shared_device_id_file() {
        let text = read_text_if_exists(&file).await.ok().flatten()?;
        let trimmed = text.trim().to_string();
        return if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        };
    }

    #[cfg(target_os = "windows")]
    {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let sub = hkcu
            .open_subkey("SOFTWARE\\Microsoft\\DeveloperTools")
            .ok()?;
        let val: String = sub.get_value(WIN_DEVICE_ID_VALUE).ok()?;
        let trimmed = val.trim().to_string();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

async fn write_shared_device_id(value: Option<&str>) -> Result<(), String> {
    if let Some(file) = shared_device_id_file() {
        return write_or_remove(&file, value).await;
    }

    #[cfg(target_os = "windows")]
    {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        match value {
            None => {
                if let Ok(sub) = hkcu.open_subkey_with_flags(
                    "SOFTWARE\\Microsoft\\DeveloperTools",
                    winreg::enums::KEY_SET_VALUE,
                ) {
                    let _ = sub.delete_value(WIN_DEVICE_ID_VALUE);
                }
                Ok(())
            }
            Some(v) => {
                let (sub, _) = hkcu
                    .create_subkey("SOFTWARE\\Microsoft\\DeveloperTools")
                    .map_err(|e| e.to_string())?;
                sub.set_value(WIN_DEVICE_ID_VALUE, &v)
                    .map_err(|e| e.to_string())?;
                Ok(())
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = value;
        Ok(())
    }
}

async fn read_snapshot() -> MachineIdSnapshot {
    let storage = read_storage_json().await.ok().flatten();
    let pick = |key: &str| -> Option<String> {
        storage
            .as_ref()
            .and_then(|m| m.get(key))
            .and_then(|v| v.as_str())
            .map(ToString::to_string)
    };
    let machine_id_file = read_text_if_exists(&machine_id_file_path())
        .await
        .ok()
        .flatten()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let service_machine_id = tokio::task::spawn_blocking(read_service_machine_id)
        .await
        .ok()
        .flatten();
    let shared_device_id = read_shared_device_id().await;

    MachineIdSnapshot {
        machine_id: pick(STORAGE_KEY_MACHINE_ID),
        dev_device_id: pick(STORAGE_KEY_DEV_DEVICE_ID),
        sqm_id: pick(STORAGE_KEY_SQM_ID),
        machine_id_file,
        service_machine_id,
        shared_device_id,
    }
}

fn same_snapshot(a: &MachineIdSnapshot, b: &MachineIdSnapshot) -> bool {
    a.machine_id.as_deref().unwrap_or("") == b.machine_id.as_deref().unwrap_or("")
        && a.dev_device_id.as_deref().unwrap_or("") == b.dev_device_id.as_deref().unwrap_or("")
        && a.sqm_id.as_deref().unwrap_or("") == b.sqm_id.as_deref().unwrap_or("")
        && a.machine_id_file.as_deref().unwrap_or("") == b.machine_id_file.as_deref().unwrap_or("")
        && a.service_machine_id.as_deref().unwrap_or("")
            == b.service_machine_id.as_deref().unwrap_or("")
        && a.shared_device_id.as_deref().unwrap_or("")
            == b.shared_device_id.as_deref().unwrap_or("")
}

fn generate_snapshot(current: &MachineIdSnapshot) -> MachineIdSnapshot {
    let _ = current;
    let dev_device_id = Uuid::new_v4().to_string();
    let mut rnd = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut rnd);
    let mut hasher = Sha256::new();
    hasher.update(rnd);
    let machine_id = hex::encode(hasher.finalize());

    #[cfg(target_os = "windows")]
    let sqm_id = Some(format!("{{{}}}", Uuid::new_v4().to_string().to_uppercase()));
    #[cfg(not(target_os = "windows"))]
    let sqm_id = Some(current.sqm_id.clone().unwrap_or_default());

    MachineIdSnapshot {
        machine_id: Some(machine_id),
        dev_device_id: Some(dev_device_id.clone()),
        shared_device_id: Some(dev_device_id),
        sqm_id,
        machine_id_file: Some(Uuid::new_v4().to_string()),
        service_machine_id: Some(Uuid::new_v4().to_string()),
    }
}

pub async fn get_machine_id_status() -> MachineIdStatus {
    let current = read_snapshot().await;
    let backup = get_machine_id_backup();
    let matches_backup = backup
        .as_ref()
        .map(|b| same_snapshot(&current, &b.ids))
        .unwrap_or(false);
    MachineIdStatus {
        current,
        backup,
        locations: locations(),
        matches_backup,
        kiro_missing: !kiro_user_data_dir().exists(),
    }
}

async fn write_snapshot(ids: &MachineIdSnapshot) -> Result<Vec<String>, String> {
    let mut warnings = Vec::new();
    write_storage_ids(ids).await?;

    if let Err(e) = write_or_remove(&machine_id_file_path(), ids.machine_id_file.as_deref()).await {
        warnings.push(format!("machineid 文件写入失败：{e}"));
    }

    let svc = ids.service_machine_id.clone();
    match tokio::task::spawn_blocking(move || write_service_machine_id(svc.as_deref())).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => warnings.push(format!("state.vscdb写入失败：{e}")),
        Err(e) => warnings.push(format!("state.vscdb写入失败：{e}")),
    }

    if let Err(e) = write_shared_device_id(ids.shared_device_id.as_deref()).await {
        warnings.push(format!("共享 deviceid写入失败：{e}"));
    }

    Ok(warnings)
}

pub async fn reset_machine_id() -> Result<MachineIdActionResult, String> {
    if !kiro_user_data_dir().exists() {
        return Err("没有找到 Kiro 数据目录，请先安装并启动一次 Kiro IDE".to_string());
    }

    let was_running = is_kiro_running().await;
    if was_running {
        let closed = close_kiro_ide().await;
        if !closed.ok {
            return Err("未能关闭 Kiro IDE，请手动退出后再试".to_string());
        }
    }

    let current = read_snapshot().await;
    if get_machine_id_backup().is_none() {
        set_machine_id_backup(Some(MachineIdBackup {
            saved_at: now_ms(),
            ids: current.clone(),
        }));
    }
    let next = generate_snapshot(&current);
    let warnings = write_snapshot(&next).await?;

    let ide_restarted = if was_running {
        open_kiro_ide().await.ok
    } else {
        false
    };

    Ok(MachineIdActionResult {
        status: get_machine_id_status().await,
        ide_closed: was_running,
        ide_restarted,
        warnings,
    })
}

pub async fn restore_machine_id() -> Result<MachineIdActionResult, String> {
    let backup = get_machine_id_backup().ok_or_else(|| "还没有备份，无法恢复".to_string())?;

    let was_running = is_kiro_running().await;
    if was_running {
        let closed = close_kiro_ide().await;
        if !closed.ok {
            return Err("未能关闭 Kiro IDE，请手动退出后再试".to_string());
        }
    }

    let warnings = write_snapshot(&backup.ids).await?;

    let ide_restarted = if was_running {
        open_kiro_ide().await.ok
    } else {
        false
    };

    Ok(MachineIdActionResult {
        status: get_machine_id_status().await,
        ide_closed: was_running,
        ide_restarted,
        warnings,
    })
}

pub fn machine_id_location_file(field: &str) -> Option<String> {
    if field == "sharedDeviceId" {
        return shared_device_id_file().map(|p| p.to_string_lossy().into_owned());
    }
    locations()
        .into_iter()
        .find(|loc| loc.field == field)
        .map(|loc| loc.path)
}
