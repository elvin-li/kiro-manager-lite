use crate::proxy::clients::install::{locate_app, AppLocateSpec};
use crate::types::RestartIdeResult;
use crate::util_child_env::apply_clean_env;
#[cfg(target_os = "windows")]
use std::path::PathBuf;
#[cfg(not(target_os = "macos"))]
use std::process::Stdio;
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const QUIT_POLL_MS: u64 = 300;
#[cfg_attr(target_os = "macos", allow(dead_code))]
const LINUX_KIRO_PATTERN: &str = "(^|/)kiro( |$)";
#[cfg_attr(target_os = "macos", allow(dead_code))]
const LINUX_KIRO_CANDIDATES: &[&str] = &[
    "/usr/bin/kiro",
    "/usr/local/bin/kiro",
    "/usr/share/kiro/kiro",
    "/opt/Kiro/kiro",
    "/opt/kiro/kiro",
    "/snap/bin/kiro",
];

#[cfg_attr(target_os = "macos", allow(dead_code))]
static LAST_KIRO_EXE: OnceLock<Mutex<Option<String>>> = OnceLock::new();

#[cfg_attr(target_os = "macos", allow(dead_code))]
fn last_exe_lock() -> &'static Mutex<Option<String>> {
    LAST_KIRO_EXE.get_or_init(|| Mutex::new(None))
}

async fn run_cmd(cmd: &str, args: &[&str], timeout_ms: u64) -> (bool, String) {
    let cmd_owned = cmd.to_string();
    let args_owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();

    let fut = tokio::task::spawn_blocking(move || {
        let mut command = Command::new(&cmd_owned);
        command.args(&args_owned);
        apply_clean_env(&mut command);
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        match command.output() {
            Ok(out) => (
                out.status.success(),
                String::from_utf8_lossy(&out.stdout).into_owned(),
            ),
            Err(_) => (false, String::new()),
        }
    });

    match tokio::time::timeout(Duration::from_millis(timeout_ms), fut).await {
        Ok(Ok(res)) => res,
        _ => (false, String::new()),
    }
}

pub async fn is_kiro_running() -> bool {
    #[cfg(target_os = "macos")]
    {
        let (_, stdout) = run_cmd("pgrep", &["-f", "Kiro.app/Contents/MacOS/"], 8_000).await;
        !stdout.trim().is_empty()
    }
    #[cfg(target_os = "windows")]
    {
        let (_, stdout) = run_cmd("tasklist", &["/FI", "IMAGENAME eq Kiro.exe", "/NH"], 8_000).await;
        stdout.to_lowercase().contains("kiro.exe")
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let (_, stdout) = run_cmd("pgrep", &["-f", LINUX_KIRO_PATTERN], 8_000).await;
        !stdout.trim().is_empty()
    }
}

async fn wait_until_stopped(attempts: usize) -> bool {
    for _ in 0..attempts {
        tokio::time::sleep(Duration::from_millis(QUIT_POLL_MS)).await;
        if !is_kiro_running().await {
            return true;
        }
    }
    false
}

#[cfg(target_os = "windows")]
async fn running_kiro_exe() -> Option<String> {
    let (_, stdout) = run_cmd(
        "powershell.exe",
        &[
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[Console]::OutputEncoding=[Text.Encoding]::UTF8; Get-Process -Name Kiro -ErrorAction SilentlyContinue | Where-Object { $_.Path } | Select-Object -First 1 -ExpandProperty Path",
        ],
        10_000,
    )
    .await;
    stdout
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && std::path::Path::new(line).exists())
        .map(ToString::to_string)
}

async fn quit_kiro() -> bool {
    if !is_kiro_running().await {
        return false;
    }

    #[cfg(target_os = "windows")]
    {
        if let Some(exe) = running_kiro_exe().await {
            *last_exe_lock().lock().unwrap() = Some(exe);
        }
    }

    #[cfg(target_os = "macos")]
    {
        run_cmd("osascript", &["-e", "quit app \"Kiro\""], 8_000).await;
    }
    #[cfg(target_os = "windows")]
    {
        run_cmd("taskkill", &["/IM", "Kiro.exe"], 8_000).await;
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        run_cmd("pkill", &["-f", LINUX_KIRO_PATTERN], 8_000).await;
    }

    if wait_until_stopped(20).await {
        return true;
    }

    #[cfg(target_os = "macos")]
    {
        run_cmd("pkill", &["-f", "Kiro.app/Contents/MacOS/"], 8_000).await;
    }
    #[cfg(target_os = "windows")]
    {
        run_cmd("taskkill", &["/F", "/IM", "Kiro.exe"], 8_000).await;
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        run_cmd("pkill", &["-9", "-f", LINUX_KIRO_PATTERN], 8_000).await;
    }

    wait_until_stopped(10).await
}

#[cfg(target_os = "windows")]
fn kiro_dirs_from_path() -> Vec<PathBuf> {
    let raw = std::env::var("PATH").unwrap_or_default();
    raw.split(';')
        .map(|s| s.replace('"', "").trim().to_string())
        .filter(|dir| !dir.is_empty() && PathBuf::from(dir).join("kiro.cmd").exists())
        .filter_map(|dir| PathBuf::from(dir).parent().map(PathBuf::from))
        .collect()
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
async fn find_kiro_executable() -> Option<String> {
    #[cfg(target_os = "windows")]
    {
        if let Some(exe) = last_exe_lock().lock().unwrap().clone() {
            if std::path::Path::new(&exe).exists() {
                return Some(exe);
            }
        }
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        let local = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Local"));
        let program_files = std::env::var_os("ProgramFiles")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("C:\\Program Files"));
        let mut win_dirs = vec![
            local.join("Programs").join("Kiro"),
            home.join("AppData").join("Local").join("Programs").join("Kiro"),
            program_files.join("Kiro"),
        ];
        win_dirs.extend(kiro_dirs_from_path());

        let spec = AppLocateSpec {
            mac_app: Some("Kiro.app"),
            win_exes: &["Kiro.exe"],
            win_dirs,
            win_keywords: &["Kiro"],
        };
        locate_app(&spec).await
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = locate_app;
        let _ = AppLocateSpec {
            mac_app: Some("Kiro.app"),
            win_exes: &["Kiro.exe"],
            win_dirs: Vec::new(),
            win_keywords: &["Kiro"],
        };
        let _ = last_exe_lock();
        LINUX_KIRO_CANDIDATES
            .iter()
            .find(|p| std::path::Path::new(p).exists())
            .map(|s| (*s).to_string())
    }
}

async fn start_kiro() -> bool {
    #[cfg(target_os = "macos")]
    {
        let (ok, _) = run_cmd("open", &["-a", "Kiro"], 8_000).await;
        ok
    }
    #[cfg(not(target_os = "macos"))]
    {
        let Some(exe) = find_kiro_executable().await else {
            log(
                "warn",
                "[KiroIDE] 没找到 Kiro IDE 可执行文件：默认目录、PATH 与注册表卸载项里都没有",
            );
            return false;
        };
        let mut cmd = Command::new(&exe);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        apply_clean_env(&mut cmd);
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const DETACHED_PROCESS: u32 = 0x00000008;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;
            cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            unsafe {
                cmd.pre_exec(|| {
                    libc_setsid();
                    Ok(())
                });
            }
        }
        match cmd.spawn() {
            Ok(_) => {
                #[cfg(target_os = "windows")]
                {
                    *last_exe_lock().lock().unwrap() = Some(exe.clone());
                }
                log("info", &format!("[KiroIDE] 已拉起 {exe}"));
                true
            }
            Err(e) => {
                log("warn", &format!("[KiroIDE] 启动 {exe} 失败：{e}"));
                false
            }
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn libc_setsid() {
    extern "C" {
        fn setsid() -> i32;
    }
    unsafe {
        let _ = setsid();
    }
}

#[derive(Debug, Clone)]
pub struct IdeActionResult {
    pub ok: bool,
    pub message: String,
}

pub async fn open_kiro_ide() -> IdeActionResult {
    let running = is_kiro_running().await;
    if start_kiro().await {
        IdeActionResult {
            ok: true,
            message: if running {
                "Kiro IDE 已切换到前台".to_string()
            } else {
                "Kiro IDE 已启动".to_string()
            },
        }
    } else {
        IdeActionResult {
            ok: false,
            message: "没找到 Kiro IDE 可执行文件，请手动打开".to_string(),
        }
    }
}

pub async fn close_kiro_ide() -> IdeActionResult {
    if !is_kiro_running().await {
        return IdeActionResult {
            ok: true,
            message: "Kiro IDE 当前没有在运行".to_string(),
        };
    }
    if quit_kiro().await {
        IdeActionResult {
            ok: true,
            message: "Kiro IDE 已关闭".to_string(),
        }
    } else {
        IdeActionResult {
            ok: false,
            message: "未能关闭 Kiro IDE，请手动退出".to_string(),
        }
    }
}

pub async fn restart_kiro_ide() -> RestartIdeResult {
    let running = is_kiro_running().await;
    let quit = if running { quit_kiro().await } else { false };

    if running && !quit {
        return RestartIdeResult {
            quit: false,
            started: false,
            message: "未能退出 Kiro IDE，请手动关闭后再打开，凭证已经写入磁盘".to_string(),
        };
    }

    if quit {
        tokio::time::sleep(Duration::from_millis(800)).await;
    }

    let started = start_kiro().await;
    if !started {
        return RestartIdeResult {
            quit,
            started: false,
            message: if quit {
                "已关闭 Kiro IDE，但没找到可执行文件，请手动打开".to_string()
            } else {
                "没找到 Kiro IDE 可执行文件，请手动打开".to_string()
            },
        };
    }

    RestartIdeResult {
        quit,
        started: true,
        message: if quit {
            "Kiro IDE 已重启".to_string()
        } else {
            "Kiro IDE 已启动".to_string()
        },
    }
}
