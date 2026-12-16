use crate::kiro::cli_auth::{find_kiro_cli_binary, kiro_cli_db};
use crate::proxy::clients::install::{find_binary, locate_app, reset_install_cache, AppLocateSpec};
use crate::types::{KiroCliToolState, KiroCrewToolState, KiroToolsInstallInfo};
use std::path::PathBuf;

#[cfg(target_os = "windows")]
fn expand_win_vars(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let bytes = value.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if let Some(end) = value[i + 1..].find('%') {
                let name = &value[i + 1..i + 1 + end];
                if let Some((_, val)) = std::env::vars().find(|(k, _)| k.eq_ignore_ascii_case(name))
                {
                    out.push_str(&val);
                } else {
                    out.push('%');
                    out.push_str(name);
                    out.push('%');
                }
                i += end + 2;
                continue;
            }
        }
        let ch = value[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

async fn fresh_win_path_dirs() -> Vec<String> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let fut = tokio::task::spawn_blocking(|| {
            let script = "[Console]::OutputEncoding=[Text.Encoding]::UTF8; [Environment]::GetEnvironmentVariable('Path','User') + ';' + [Environment]::GetEnvironmentVariable('Path','Machine')";
            let mut cmd = std::process::Command::new("powershell.exe");
            cmd.args(["-NoProfile", "-NonInteractive", "-Command", script]);
            cmd.creation_flags(CREATE_NO_WINDOW);
            match cmd.output() {
                Ok(out) if out.status.success() => {
                    let s = String::from_utf8_lossy(&out.stdout);
                    s.split(';')
                        .map(|d| expand_win_vars(d.trim()))
                        .filter(|d| !d.is_empty())
                        .collect()
                }
                _ => Vec::new(),
            }
        });
        match tokio::time::timeout(std::time::Duration::from_secs(8), fut).await {
            Ok(Ok(dirs)) => dirs,
            _ => Vec::new(),
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        Vec::new()
    }
}

fn crew_app_spec() -> AppLocateSpec {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    let local_programs = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("AppData").join("Local"))
        .join("Programs");
    let program_files = std::env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("C:\\Program Files"));

    AppLocateSpec {
        mac_app: Some("Kiro Crew.app"),
        win_exes: &["Kiro Crew.exe", "KiroCrew.exe", "kirocrew-desktop.exe"],
        win_dirs: vec![
            local_programs.join("Kiro Crew"),
            local_programs.join("KiroCrew"),
            program_files.join("Kiro Crew"),
        ],
        win_keywords: &["Kiro Crew", "KiroCrew"],
    }
}

fn node_platform_name() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "darwin"
    }
    #[cfg(target_os = "windows")]
    {
        "win32"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        "linux"
    }
}

pub async fn detect_kiro_tools(fresh: bool) -> KiroToolsInstallInfo {
    if fresh {
        reset_install_cache();
    }
    let spec = crew_app_spec();
    let (path_dirs, crew_app_found) = tokio::join!(fresh_win_path_dirs(), locate_app(&spec));

    let kiro_cli_path = find_kiro_cli_binary(&path_dirs);
    let crew_cli =
        find_binary("kirocrew", &path_dirs).or_else(|| find_binary("kirocrew-desktop", &path_dirs));
    let crew_kind = if crew_cli.is_some() {
        Some("cli".to_string())
    } else if crew_app_found.is_some() {
        Some("app".to_string())
    } else {
        None
    };
    let crew_path = crew_cli.or(crew_app_found);

    KiroToolsInstallInfo {
        platform: node_platform_name().to_string(),
        kiro_cli: KiroCliToolState {
            installed: kiro_cli_path.is_some(),
            path: kiro_cli_path,
            db_exists: kiro_cli_db().db_exists,
        },
        crew: KiroCrewToolState {
            installed: crew_path.is_some(),
            path: crew_path,
            kind: crew_kind,
        },
    }
}
