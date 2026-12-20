// 单实例控制与唤醒：监听本机回环端口，将第二个实例的启动 / 深度链接转交给主实例
use crate::events::{emit, AppEvent};
use crate::logging::log;
use crate::runtime::spawn;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

static PRIMARY_GUARD: OnceLock<Mutex<Option<SingleInstanceGuard>>> = OnceLock::new();

fn primary_guard() -> &'static Mutex<Option<SingleInstanceGuard>> {
    PRIMARY_GUARD.get_or_init(|| Mutex::new(None))
}

pub struct SingleInstanceGuard {
    _guard_file: File,
    lock_path: PathBuf,
    nonce: String,
    listener: Option<TcpListener>,
    released: bool,
}

impl SingleInstanceGuard {
    pub fn lock_path(&self) -> &Path {
        &self.lock_path
    }

    pub fn nonce(&self) -> &str {
        &self.nonce
    }

    pub fn take_listener(&mut self) -> Option<TcpListener> {
        self.listener.take()
    }

    pub fn release(&mut self) {
        if !self.released {
            self.released = true;
            release_lock_if_owned(&self.lock_path, &self.nonce);
        }
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        self.release();
    }
}

enum GuardLockStatus {
    Acquired(File),
    AlreadyLocked,
}

fn try_lock_guard_file(guard_path: &Path) -> Result<GuardLockStatus, String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::io::AsRawFd;

        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create(true).mode(0o600);
        let file = opts
            .open(guard_path)
            .map_err(|e| format!("打开单实例保护锁失败：{e}"))?;
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            return Ok(GuardLockStatus::Acquired(file));
        }
        let err = std::io::Error::last_os_error();
        if err
            .raw_os_error()
            .map_or(false, |code| code == libc::EWOULDBLOCK || code == libc::EAGAIN)
        {
            return Ok(GuardLockStatus::AlreadyLocked);
        }
        Err(format!("获取单实例保护锁失败：{err}"))
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;

        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create(true).share_mode(0);
        match opts.open(guard_path) {
            Ok(file) => Ok(GuardLockStatus::Acquired(file)),
            Err(e) if e.raw_os_error() == Some(32) || e.raw_os_error() == Some(33) => {
                Ok(GuardLockStatus::AlreadyLocked)
            }
            Err(e) => Err(format!("获取单实例保护锁失败：{e}")),
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open(guard_path)
            .map_err(|e| format!("打开单实例保护锁失败：{e}"))?;
        Ok(GuardLockStatus::Acquired(file))
    }
}

fn should_skip() -> bool {
    std::env::var("KIRO_LITE_SKIP_SINGLE_INSTANCE")
        .map(|v| matches!(v.trim(), "1" | "true" | "TRUE"))
        .unwrap_or(false)
}

pub fn extract_arg_message(args: &[String]) -> String {
    for arg in args.iter().skip(1) {
        let trimmed = arg.trim();
        if crate::desktop::protocol::is_app_protocol_url(trimmed)
            || crate::desktop::protocol::is_kiro_protocol_url(trimmed)
            || trimmed
                .to_ascii_lowercase()
                .starts_with("kiro-account-lite://")
        {
            let sanitized = trimmed.replace(['\r', '\n'], "");
            return format!("URL {sanitized}");
        }
    }
    "SHOW".to_string()
}

fn parse_lock_entry(lock_content: &str) -> Option<(SocketAddr, &str)> {
    let mut parts = lock_content.split_whitespace();
    let addr_str = parts.next()?;
    let nonce = parts.next()?;
    if addr_str.is_empty() || nonce.is_empty() {
        return None;
    }
    let addr = addr_str.parse::<SocketAddr>().ok()?;
    Some((addr, nonce))
}

pub fn parse_legacy_lock_addr(lock_content: &str) -> Option<SocketAddr> {
    let mut parts = lock_content.split_whitespace();
    let addr_str = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let addr = addr_str.parse::<SocketAddr>().ok()?;
    if !addr.ip().is_loopback() {
        return None;
    }
    Some(addr)
}

pub fn try_notify_legacy_existing(lock_content: &str, message: &str) -> bool {
    let Some(addr) = parse_legacy_lock_addr(lock_content) else {
        return false;
    };
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(800)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(800)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(800)));
    let sanitized_msg = message.replace(['\r', '\n'], "");
    writeln!(stream, "{sanitized_msg}").is_ok() && stream.flush().is_ok()
}

pub fn try_notify_existing(lock_content: &str, message: &str) -> bool {
    let Some((addr, nonce)) = parse_lock_entry(lock_content) else {
        return false;
    };
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(1200)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(1200)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(1200)));
    let sanitized_msg = message.replace(['\r', '\n'], "");
    if writeln!(stream, "HELLO {nonce} {sanitized_msg}").is_err() || stream.flush().is_err() {
        return false;
    }
    let mut reader = BufReader::new(stream);
    let mut reply = String::new();
    if reader.read_line(&mut reply).is_err() {
        return false;
    }
    reply.trim() == format!("OK {nonce}")
}

fn release_lock_if_owned(lock_path: &Path, nonce: &str) -> bool {
    let Ok(content) = fs::read_to_string(lock_path) else {
        return false;
    };
    if content.split_whitespace().nth(1) == Some(nonce) {
        return fs::remove_file(lock_path).is_ok();
    }
    false
}

/// 在指定目录获取基于 OS 锁（`flock` / Windows exclusive open）的单实例锁。
/// - `Ok(Some(guard))` 表示当前进程成为主实例（持有 `guard` 期间不会发生竞态删除）。
/// - `Ok(None)` 表示已有主实例运行（包括仍在启动中的主实例或活跃旧版锁）。
pub fn try_acquire_single_instance_in_dir(
    dir: &Path,
    message: &str,
) -> Result<Option<SingleInstanceGuard>, String> {
    fs::create_dir_all(dir).map_err(|e| format!("创建单实例锁目录失败：{e}"))?;
    let guard_path = dir.join(".instance.guard");
    let lock_path = dir.join(".instance.lock");

    let guard_file = match try_lock_guard_file(&guard_path)? {
        GuardLockStatus::AlreadyLocked => {
            for _ in 0..6 {
                let existing = fs::read_to_string(&lock_path).unwrap_or_default();
                if !existing.trim().is_empty()
                    && (try_notify_existing(&existing, message)
                        || try_notify_legacy_existing(&existing, message))
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            return Ok(None);
        }
        GuardLockStatus::Acquired(file) => file,
    };

    let existing = fs::read_to_string(&lock_path).unwrap_or_default();
    if !existing.trim().is_empty()
        && (try_notify_existing(&existing, message)
            || try_notify_legacy_existing(&existing, message))
    {
        return Ok(None);
    }

    let std_listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("绑定单实例监听端口失败：{e}"))?;
    let local_addr = std_listener
        .local_addr()
        .map_err(|e| format!("读取单实例端口失败：{e}"))?;
    std_listener
        .set_nonblocking(true)
        .map_err(|e| format!("设置单实例非阻塞失败：{e}"))?;

    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let content = format!("{local_addr} {nonce} {}\n", std::process::id());
    crate::utils::write_file_atomic_sync_with_mode(&lock_path, content.as_bytes(), Some(0o600))
        .map_err(|e| format!("写入单实例锁文件失败：{e}"))?;

    Ok(Some(SingleInstanceGuard {
        _guard_file: guard_file,
        lock_path,
        nonce,
        listener: Some(std_listener),
        released: false,
    }))
}

/// 检查并获取单实例锁。
/// - 返回 `Ok(true)` 表示当前进程是主实例（已在后台启动监听）。
/// - 返回 `Ok(false)` 表示已有主实例运行，已把唤醒/深度链接转交过去，调用方应直接退出。
pub fn acquire_single_instance(data_dir: Option<PathBuf>) -> Result<bool, String> {
    if should_skip() {
        return Ok(true);
    }

    let args: Vec<String> = std::env::args().collect();
    let msg = extract_arg_message(&args);
    let dir = data_dir.unwrap_or_else(crate::store::get_data_dir);

    let Some(mut guard) = try_acquire_single_instance_in_dir(&dir, &msg)? else {
        return Ok(false);
    };

    let nonce = guard.nonce().to_string();
    let std_listener = guard.take_listener();

    if let Ok(mut slot) = primary_guard().lock() {
        *slot = Some(guard);
    }

    if let Some(std_listener) = std_listener {
        spawn(async move {
            let Ok(listener) = tokio::net::TcpListener::from_std(std_listener) else {
                return;
            };
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                let expected_nonce = nonce.clone();
                tokio::task::spawn_blocking(move || {
                    let Ok(std_stream) = stream.into_std() else {
                        return;
                    };
                    let _ = std_stream.set_read_timeout(Some(Duration::from_millis(500)));
                    let _ = std_stream.set_write_timeout(Some(Duration::from_millis(500)));
                    let mut reader = BufReader::new(std_stream);
                    let mut line = String::new();
                    if reader.read_line(&mut line).is_err() {
                        return;
                    }
                    let trimmed = line.trim();
                    let Some(rest) = trimmed.strip_prefix("HELLO ") else {
                        return;
                    };
                    let Some((incoming_nonce, payload)) = rest.split_once(' ') else {
                        return;
                    };
                    if incoming_nonce != expected_nonce {
                        return;
                    }
                    let mut writer = reader.into_inner();
                    if writeln!(writer, "OK {expected_nonce}").is_err() || writer.flush().is_err() {
                        return;
                    }
                    let payload = payload.trim();
                    if let Some(url) = payload.strip_prefix("URL ") {
                        crate::handle_incoming_url(url.trim());
                    } else if payload == "SHOW" {
                        log("info", "[SingleInstance] 收到唤醒请求，显示主窗口");
                        crate::desktop::window_mac::show_and_focus_main_window();
                        emit(AppEvent::ShowMainWindow);
                    }
                });
            }
        });
    }

    Ok(true)
}

/// 退出时清理锁文件（仅当锁文件仍包含当前实例的 nonce 时清理）
pub fn release_single_instance_lock() {
    if should_skip() {
        return;
    }
    if let Ok(mut slot) = primary_guard().lock() {
        if let Some(mut guard) = slot.take() {
            guard.release();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_arg_message_supports_all_protocols() {
        assert_eq!(
            extract_arg_message(&[
                "app".to_string(),
                "kiro-manager-lite://accounts".to_string(),
            ]),
            "URL kiro-manager-lite://accounts"
        );
        assert_eq!(
            extract_arg_message(&["app".to_string(), "kml://home".to_string()]),
            "URL kml://home"
        );
        assert_eq!(
            extract_arg_message(&["app".to_string(), "kiro://auth?code=1".to_string()]),
            "URL kiro://auth?code=1"
        );
        assert_eq!(
            extract_arg_message(&[
                "app".to_string(),
                "kiro-account-lite://settings".to_string(),
            ]),
            "URL kiro-account-lite://settings"
        );
        assert_eq!(extract_arg_message(&["app".to_string()]), "SHOW");
        assert_eq!(
            extract_arg_message(&["app".to_string(), "https://example.com".to_string()]),
            "SHOW"
        );
    }

    #[test]
    fn try_notify_existing_rejects_legacy_and_non_kiro_listener() {
        // Legacy format without nonce
        assert!(!try_notify_existing("127.0.0.1:12345", "SHOW"));
        assert!(!try_notify_existing("", "SHOW"));

        // Non-Kiro listener that doesn't echo OK <nonce>
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let mut buf = [0u8; 64];
                let _ = std::io::Read::read(&mut s, &mut buf);
                let _ = writeln!(s, "HTTP/1.1 400 Bad Request");
                let _ = s.flush();
            }
        });
        assert!(!try_notify_existing(&format!("{addr} deadbeef 999"), "SHOW"));
        let _ = handle.join();
    }

    #[test]
    fn try_notify_existing_accepts_matching_handshake() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let nonce = "abc123nonce";
        let handle = std::thread::spawn(move || {
            if let Ok((s, _)) = listener.accept() {
                let mut reader = BufReader::new(s);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert_eq!(line.trim(), format!("HELLO {nonce} SHOW"));
                let mut w = reader.into_inner();
                writeln!(w, "OK {nonce}").unwrap();
                w.flush().unwrap();
            }
        });
        assert!(try_notify_existing(&format!("{addr} {nonce} 42"), "SHOW"));
        handle.join().unwrap();
    }

    #[test]
    fn release_lock_checks_nonce_ownership() {
        let path = std::env::temp_dir().join(format!(
            "kiro-lite-instance-test-{}.lock",
            uuid::Uuid::new_v4().simple()
        ));
        fs::write(&path, "127.0.0.1:9999 othernonce 111\n").unwrap();
        assert!(!release_lock_if_owned(&path, "mynonce"));
        assert!(path.exists());
        assert!(release_lock_if_owned(&path, "othernonce"));
        assert!(!path.exists());
    }
}
