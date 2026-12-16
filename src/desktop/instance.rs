// 单实例控制与唤醒：监听本机回环端口，将第二个实例的启动 / 深度链接转交给主实例
use crate::events::{emit, AppEvent};
use crate::logging::log;
use crate::runtime::spawn;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

static LOCK_DIR: OnceLock<PathBuf> = OnceLock::new();

fn lock_file_path() -> Option<PathBuf> {
    if let Some(dir) = LOCK_DIR.get() {
        return Some(dir.join(".instance.lock"));
    }
    Some(crate::store::get_data_dir().join(".instance.lock"))
}

fn should_skip() -> bool {
    std::env::var("KIRO_LITE_SKIP_SINGLE_INSTANCE")
        .map(|v| matches!(v.trim(), "1" | "true" | "TRUE"))
        .unwrap_or(false)
}

fn extract_arg_message(args: &[String]) -> String {
    for arg in args.iter().skip(1) {
        if arg.starts_with("kiro-account-lite://") || arg.starts_with("kiro://") {
            return format!("URL {arg}");
        }
    }
    "SHOW".to_string()
}

fn try_notify_existing(addr_str: &str, message: &str) -> bool {
    let Ok(addr) = addr_str.trim().parse::<SocketAddr>() else {
        return false;
    };
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(350)) else {
        return false;
    };
    let _ = stream.set_write_timeout(Some(Duration::from_millis(350)));
    let _ = writeln!(stream, "{message}");
    let _ = stream.flush();
    true
}

/// 检查并获取单实例锁。
/// - 返回 `Ok(true)` 表示当前进程是主实例（已在后台启动监听）。
/// - 返回 `Ok(false)` 表示已有主实例运行，已把唤醒/深度链接转交过去，调用方应直接退出。
pub fn acquire_single_instance(data_dir: Option<PathBuf>) -> Result<bool, String> {
    if let Some(d) = data_dir {
        let _ = LOCK_DIR.set(d);
    }
    if should_skip() {
        return Ok(true);
    }

    let args: Vec<String> = std::env::args().collect();
    let msg = extract_arg_message(&args);

    let Some(lock_path) = lock_file_path() else {
        return Ok(true);
    };

    if let Ok(existing_addr) = fs::read_to_string(&lock_path) {
        if !existing_addr.trim().is_empty() && try_notify_existing(&existing_addr, &msg) {
            return Ok(false);
        }
    }

    if let Some(parent) = lock_path.parent() {
        let _ = fs::create_dir_all(parent);
    }

    let std_listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("绑定单实例监听端口失败：{e}"))?;
    let local_addr = std_listener
        .local_addr()
        .map_err(|e| format!("读取单实例端口失败：{e}"))?;
    std_listener
        .set_nonblocking(true)
        .map_err(|e| format!("设置单实例非阻塞失败：{e}"))?;

    let _ = fs::write(&lock_path, local_addr.to_string());

    spawn(async move {
        let Ok(listener) = tokio::net::TcpListener::from_std(std_listener) else {
            return;
        };
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            };
            tokio::task::spawn_blocking(move || {
                let Ok(std_stream) = stream.into_std() else {
                    return;
                };
                let _ = std_stream.set_read_timeout(Some(Duration::from_millis(500)));
                let mut reader = BufReader::new(std_stream);
                let mut line = String::new();
                if reader.read_line(&mut line).is_ok() {
                    let trimmed = line.trim();
                    if let Some(url) = trimmed.strip_prefix("URL ") {
                        crate::handle_incoming_url(url.trim());
                    } else if trimmed == "SHOW" {
                        log("info", "[SingleInstance] 收到唤醒请求，显示主窗口");
                        crate::desktop::window_mac::show_and_focus_main_window();
                        emit(AppEvent::ShowMainWindow);
                    }
                }
            });
        }
    });

    Ok(true)
}

/// 退出时清理锁文件（仅当锁文件仍指向当前实例或存在时清理）
pub fn release_single_instance_lock() {
    if should_skip() {
        return;
    }
    if let Some(lock_path) = lock_file_path() {
        let _ = fs::remove_file(lock_path);
    }
}
