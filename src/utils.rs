use rand::RngCore;
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

const ATOMIC_TMP_SUFFIX: &str = ".kiro-manager.tmp";
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);
static PATH_LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();

fn path_lock_key(file: &Path) -> PathBuf {
    let parent = file
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let canon_parent = std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
    match file.file_name() {
        Some(name) => canon_parent.join(name),
        None => file.to_path_buf(),
    }
}

fn path_mutex(file: &Path) -> Arc<Mutex<()>> {
    let key = path_lock_key(file);
    let map = PATH_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .entry(key)
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn local_date() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

pub fn local_iso(at_ms: i64) -> String {
    use chrono::{Local, TimeZone};
    Local
        .timestamp_millis_opt(at_ms)
        .single()
        .unwrap_or_else(Local::now)
        .format("%Y-%m-%dT%H:%M:%S%:z")
        .to_string()
}

pub fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

pub fn set_private_file_permissions(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn unique_tmp_path(file: &Path) -> PathBuf {
    let base = file
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let pid = std::process::id();
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let rand_val = rand::thread_rng().next_u64();
    file.with_file_name(format!("{base}.{pid}.{seq}.{rand_val:016x}{ATOMIC_TMP_SUFFIX}"))
}

pub fn write_file_atomic_sync_with_mode(
    file: &Path,
    content: &[u8],
    mode: Option<u32>,
) -> std::io::Result<()> {
    if let Some(parent) = file.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }

    let lock = path_mutex(file);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());

    let (tmp, mut f) = {
        let mut last_err = None;
        let mut created = None;
        for _ in 0..8 {
            let candidate = unique_tmp_path(file);
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            if let Some(m) = mode {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(m);
            }
            match opts.open(&candidate) {
                Ok(handle) => {
                    created = Some((candidate, handle));
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    last_err = Some(e);
                    continue;
                }
                Err(e) => return Err(e),
            }
        }
        match created {
            Some(pair) => pair,
            None => {
                return Err(last_err.unwrap_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::AlreadyExists,
                        "failed to allocate unique temp file",
                    )
                }));
            }
        }
    };

    if let Err(err) = (|| -> std::io::Result<()> {
        f.write_all(content)?;
        let _ = f.sync_all();
        Ok(())
    })() {
        drop(f);
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    drop(f);

    #[cfg(unix)]
    if let Some(m) = mode {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(m))?;
    }
    #[cfg(not(unix))]
    let _ = mode;

    #[cfg(unix)]
    {
        if let Err(err) = std::fs::rename(&tmp, file) {
            let _ = std::fs::remove_file(&tmp);
            return Err(err);
        }
    }
    #[cfg(windows)]
    {
        if let Err(err) = replace_file_windows(&tmp, file) {
            let _ = std::fs::remove_file(&tmp);
            return Err(err);
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        if let Err(err) = replace_file_via_backup(&tmp, file) {
            let _ = std::fs::remove_file(&tmp);
            return Err(err);
        }
    }

    Ok(())
}

#[cfg(windows)]
fn replace_file_windows(tmp: &Path, target: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;

    #[link(name = "kernel32")]
    extern "system" {
        fn MoveFileExW(
            lp_existing_file_name: *const u16,
            lp_new_file_name: *const u16,
            dw_flags: u32,
        ) -> i32;
    }

    let tmp_w: Vec<u16> = tmp.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let target_w: Vec<u16> = target
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let ok = unsafe {
        MoveFileExW(
            tmp_w.as_ptr(),
            target_w.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Safe non-atomic fallback for platforms without POSIX atomic rename or Win32 `MoveFileExW`:
/// moves `target` to a sibling backup first and restores it if moving `tmp -> target` fails.
pub fn replace_file_via_backup(tmp: &Path, target: &Path) -> std::io::Result<()> {
    static BAK_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    if std::fs::rename(tmp, target).is_ok() {
        return Ok(());
    }
    if !target.exists() {
        return std::fs::rename(tmp, target);
    }

    let seq = BAK_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let pid = std::process::id();
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("target");
    let bak = target.with_file_name(format!(".{file_name}.bak.{pid}.{seq}"));

    std::fs::rename(target, &bak)?;
    match std::fs::rename(tmp, target) {
        Ok(()) => {
            let _ = std::fs::remove_file(&bak);
            Ok(())
        }
        Err(err) => {
            let _ = std::fs::rename(&bak, target);
            Err(err)
        }
    }
}

pub fn write_file_atomic_sync(file: &Path, content: &[u8]) -> std::io::Result<()> {
    write_file_atomic_sync_with_mode(file, content, None)
}

pub async fn write_file_atomic(
    file: &Path,
    content: &[u8],
    mode: Option<u32>,
) -> std::io::Result<()> {
    let file_owned = file.to_path_buf();
    let content_owned = content.to_vec();
    tokio::task::spawn_blocking(move || {
        write_file_atomic_sync_with_mode(&file_owned, &content_owned, mode)
    })
    .await
    .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?
}

pub async fn read_text_if_exists(file: &Path) -> std::io::Result<Option<String>> {
    match tokio::fs::read_to_string(file).await {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        prefix
    } else {
        text.to_string()
    }
}
