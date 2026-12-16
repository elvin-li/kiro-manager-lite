use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const ATOMIC_TMP_SUFFIX: &str = ".kiro-manager.tmp";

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

pub fn write_file_atomic_sync(file: &Path, content: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = file.with_file_name(format!(
        "{}{}",
        file.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        ATOMIC_TMP_SUFFIX
    ));
    std::fs::write(&tmp, content)?;
    if std::fs::rename(&tmp, file).is_err() {
        std::fs::write(file, content)?;
        let _ = std::fs::remove_file(&tmp);
    }
    Ok(())
}

pub async fn write_file_atomic(file: &Path, content: &[u8], mode: Option<u32>) -> std::io::Result<()> {
    if let Some(parent) = file.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let tmp = file.with_file_name(format!(
        "{}{}",
        file.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        ATOMIC_TMP_SUFFIX
    ));
    tokio::fs::write(&tmp, content).await?;
    #[cfg(unix)]
    if let Some(m) = mode {
        use std::os::unix::fs::PermissionsExt;
        let _ = tokio::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(m)).await;
    }
    #[cfg(not(unix))]
    let _ = mode;

    if tokio::fs::rename(&tmp, file).await.is_err() {
        tokio::fs::write(file, content).await?;
        let _ = tokio::fs::remove_file(&tmp).await;
    }
    #[cfg(unix)]
    if let Some(m) = mode {
        use std::os::unix::fs::PermissionsExt;
        let _ = tokio::fs::set_permissions(file, std::fs::Permissions::from_mode(m)).await;
    }
    Ok(())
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
