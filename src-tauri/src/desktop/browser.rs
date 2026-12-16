// 外部浏览器打开：支持无痕/隐私窗口，找不到可用浏览器时回退到系统默认浏览器
use crate::logging::log;
use crate::store::get_data_dir;
use crate::types::BrowserOpenInfo;
use crate::util_child_env::apply_clean_env;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use tauri::{AppHandle, Runtime};
use tauri_plugin_opener::OpenerExt;

/// 只放行 http(s)：自定义协议可能被诱导拉起本地程序
pub fn is_http_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Family {
    Chromium,
    Edge,
    Firefox,
}

impl Family {
    fn dir_name(self) -> &'static str {
        match self {
            Family::Chromium => "chromium",
            Family::Edge => "edge",
            Family::Firefox => "firefox",
        }
    }
}

struct Candidate {
    name: &'static str,
    family: Family,
    bin: String,
}

#[cfg(target_os = "macos")]
fn candidates() -> Vec<Candidate> {
    let mut roots = vec![PathBuf::from("/Applications")];
    if let Some(home) = dirs::home_dir() {
        roots.push(home.join("Applications"));
    }
    let apps: [(&str, Family, &str); 5] = [
        (
            "Google Chrome",
            Family::Chromium,
            "Google Chrome.app/Contents/MacOS/Google Chrome",
        ),
        (
            "Microsoft Edge",
            Family::Edge,
            "Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        ),
        (
            "Brave",
            Family::Chromium,
            "Brave Browser.app/Contents/MacOS/Brave Browser",
        ),
        (
            "Chromium",
            Family::Chromium,
            "Chromium.app/Contents/MacOS/Chromium",
        ),
        (
            "Firefox",
            Family::Firefox,
            "Firefox.app/Contents/MacOS/firefox",
        ),
    ];
    let mut out = Vec::new();
    for root in roots {
        for (name, family, relative) in apps {
            out.push(Candidate {
                name,
                family,
                bin: root.join(relative).to_string_lossy().into_owned(),
            });
        }
    }
    out
}

#[cfg(target_os = "windows")]
fn candidates() -> Vec<Candidate> {
    let dirs_list: Vec<PathBuf> = ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"]
        .iter()
        .filter_map(|k| std::env::var_os(k))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .collect();
    let apps: [(&str, Family, &str); 4] = [
        (
            "Google Chrome",
            Family::Chromium,
            "Google\\Chrome\\Application\\chrome.exe",
        ),
        (
            "Microsoft Edge",
            Family::Edge,
            "Microsoft\\Edge\\Application\\msedge.exe",
        ),
        (
            "Brave",
            Family::Chromium,
            "BraveSoftware\\Brave-Browser\\Application\\brave.exe",
        ),
        (
            "Firefox",
            Family::Firefox,
            "Mozilla Firefox\\firefox.exe",
        ),
    ];
    let mut out = Vec::new();
    for dir in dirs_list {
        for (name, family, relative) in apps {
            out.push(Candidate {
                name,
                family,
                bin: dir.join(relative).to_string_lossy().into_owned(),
            });
        }
    }
    out
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn candidates() -> Vec<Candidate> {
    vec![
        Candidate {
            name: "Google Chrome",
            family: Family::Chromium,
            bin: "google-chrome".to_string(),
        },
        Candidate {
            name: "Google Chrome",
            family: Family::Chromium,
            bin: "google-chrome-stable".to_string(),
        },
        Candidate {
            name: "Chromium",
            family: Family::Chromium,
            bin: "chromium".to_string(),
        },
        Candidate {
            name: "Chromium",
            family: Family::Chromium,
            bin: "chromium-browser".to_string(),
        },
        Candidate {
            name: "Brave",
            family: Family::Chromium,
            bin: "brave-browser".to_string(),
        },
        Candidate {
            name: "Microsoft Edge",
            family: Family::Edge,
            bin: "microsoft-edge".to_string(),
        },
        Candidate {
            name: "Firefox",
            family: Family::Firefox,
            bin: "firefox".to_string(),
        },
    ]
}

static RESOLVED_COMMANDS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn available(candidate: &Candidate) -> bool {
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let cache = RESOLVED_COMMANDS.get_or_init(|| Mutex::new(HashSet::new()));
        if cache.lock().unwrap().contains(&candidate.bin) {
            return true;
        }
        let mut cmd = Command::new("which");
        cmd.arg(&candidate.bin)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        apply_clean_env(&mut cmd);
        let found = cmd.status().map(|s| s.success()).unwrap_or(false);
        if found {
            cache.lock().unwrap().insert(candidate.bin.clone());
        }
        found
    }
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        let _ = &RESOLVED_COMMANDS;
        Path::new(&candidate.bin).exists()
    }
}

fn login_profile_dir(family: Family) -> PathBuf {
    let dir = get_data_dir().join("login-browser").join(family.dir_name());
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn private_args(candidate: &Candidate) -> Vec<String> {
    match candidate.family {
        Family::Edge => vec![
            "-inprivate".to_string(),
            format!("--user-data-dir={}", login_profile_dir(Family::Edge).display()),
            "--no-first-run".to_string(),
        ],
        Family::Firefox => vec!["-private-window".to_string()],
        Family::Chromium => vec![
            "--incognito".to_string(),
            format!(
                "--user-data-dir={}",
                login_profile_dir(Family::Chromium).display()
            ),
            "--no-first-run".to_string(),
            "--no-default-browser-check".to_string(),
        ],
    }
}

async fn launch(candidate: &Candidate, url: &str) -> bool {
    let bin = candidate.bin.clone();
    let mut args = private_args(candidate);
    args.push(url.to_string());

    let spawned = tokio::task::spawn_blocking(move || {
        let mut cmd = Command::new(&bin);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        apply_clean_env(&mut cmd);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
        }
        cmd.spawn()
    })
    .await;

    let Ok(Ok(mut child)) = spawned else {
        return false;
    };

    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    match child.try_wait() {
        Ok(Some(status)) => status.success(),
        Ok(None) => true,
        Err(_) => false,
    }
}

/// 打开外部链接。private_mode 为真时依次尝试本机已安装浏览器的无痕窗口，
/// 全部不可用时回退系统默认浏览器。
pub async fn open_url<R: Runtime>(
    app: &AppHandle<R>,
    url: &str,
    private_mode: Option<bool>,
) -> Result<BrowserOpenInfo, String> {
    let trimmed = url.trim();
    if !is_http_url(trimmed) {
        return Err("仅支持 http/https 链接".to_string());
    }

    if private_mode.unwrap_or(false) {
        for candidate in candidates() {
            if !available(&candidate) {
                continue;
            }
            if launch(&candidate, trimmed).await {
                log(
                    "info",
                    &format!("[Browser] opened in {} private window", candidate.name),
                );
                return Ok(BrowserOpenInfo {
                    private_mode: true,
                    browser: Some(candidate.name.to_string()),
                });
            }
        }
        log(
            "warn",
            "[Browser] no private-capable browser found, falling back to default browser",
        );
    }

    app.opener()
        .open_url(trimmed, None::<&str>)
        .map_err(|e| e.to_string())?;

    Ok(BrowserOpenInfo {
        private_mode: false,
        browser: None,
    })
}
