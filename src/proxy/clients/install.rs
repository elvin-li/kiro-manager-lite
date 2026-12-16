// 一键接入的安装检测：找到各客户端装在哪里，macOS 与 Windows 分开处理
//
// 查找顺序：用户手动指定 → 默认安装位置 → 系统索引（macOS Spotlight / Windows 注册表与 MSIX 包）。
// 默认位置只覆盖官方安装器的落点，用户装到别处（外置盘、D:\Apps、便携版）时靠后两步兜底，
// 仍然找不到的，界面上让用户自己选一次，存进 store 以后直接用。

use crate::store::{get_proxy_client_paths, set_proxy_client_path};
use crate::util_child_env::apply_clean_env_tokio;
use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const IS_MAC: bool = cfg!(target_os = "macos");
const IS_WIN: bool = cfg!(target_os = "windows");

#[derive(Debug, Clone)]
pub struct AppLocateSpec {
    pub mac_app: Option<&'static str>,
    pub win_exes: &'static [&'static str],
    pub win_dirs: Vec<PathBuf>,
    pub win_keywords: &'static [&'static str],
}

#[derive(Debug, Clone)]
pub struct PickDialogSpec {
    pub title: String,
    pub default_path: Option<String>,
    pub filters: Vec<(String, Vec<String>)>,
    pub directory: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct InstallLocation {
    pub path: Option<String>,
    pub custom: bool,
}

pub(crate) fn home_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

struct WinDirs {
    local: PathBuf,
    roaming: PathBuf,
    programs: PathBuf,
    pf: PathBuf,
    pf86: PathBuf,
}

/// Windows 的几个根目录；环境变量缺失时按默认布局拼，不能直接拼出一个 undefined\xxx
fn win_dirs() -> WinDirs {
    let home = home_dir();
    let local = std::env::var("LOCALAPPDATA")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("AppData").join("Local"));
    let roaming = std::env::var("APPDATA")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("AppData").join("Roaming"));
    let programs = local.join("Programs");
    let pf = std::env::var("ProgramFiles")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
    let pf86 = std::env::var("ProgramFiles(x86)")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)"));
    WinDirs {
        local,
        roaming,
        programs,
        pf,
        pf86,
    }
}

/// Qoder CN 的 Windows 版自带一个启动器，state.ini 记着 installDir 和 appExecutable
fn qoder_launcher_dirs() -> Vec<PathBuf> {
    let program_data = std::env::var("PROGRAMDATA")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    let roots = [win_dirs().local, program_data];
    let mut out = Vec::new();
    for root in roots {
        let launcher = root.join("Qoder CN").join("Qoder CN Launcher");
        for name in ["state.ini", "state.system.ini"] {
            let Ok(raw) = std::fs::read_to_string(launcher.join(name)) else {
                continue;
            };
            let text = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
            let mut kv = HashMap::new();
            for line in text.lines() {
                if let Some((k, v)) = line.split_once('=') {
                    kv.insert(k.trim(), v.trim());
                }
            }
            let Some(dir) = kv.get("installDir").copied().filter(|s| !s.is_empty()) else {
                continue;
            };
            if let Some(exe) = kv.get("appExecutable").copied().filter(|s| !s.is_empty()) {
                let exe_path = Path::new(dir).join(exe);
                if let Some(parent) = exe_path.parent() {
                    out.push(parent.to_path_buf());
                }
            }
            out.push(PathBuf::from(dir));
        }
    }
    out
}

async fn run_quiet(command: &str, args: &[&str], timeout_ms: u64) -> String {
    let mut cmd = tokio::process::Command::new(command);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    apply_clean_env_tokio(&mut cmd);
    #[cfg(windows)]
    {
        cmd.creation_flags(0x08000000);
    }
    let fut = cmd.output();
    match tokio::time::timeout(Duration::from_millis(timeout_ms), fut).await {
        Ok(Ok(out)) if out.status.success() => String::from_utf8_lossy(&out.stdout).into_owned(),
        _ => String::new(),
    }
}

// ============ 命令行工具 ============

fn nvm_bin_dirs() -> Vec<PathBuf> {
    let root = home_dir().join(".nvm").join("versions").join("node");
    let Ok(rd) = std::fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("bin"))
        .filter(|d| d.exists())
        .collect();
    dirs.sort();
    dirs.reverse(); // 版本号倒序，优先用新的
    dirs
}

/// 可能放着命令行工具的目录
fn bin_dirs() -> Vec<PathBuf> {
    let home = home_dir();
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    dirs.push(home.join(".local").join("bin"));
    dirs.push(home.join(".bun").join("bin"));

    if IS_WIN {
        let wd = win_dirs();
        dirs.push(wd.roaming.join("npm"));
        dirs.push(wd.local.join("pnpm"));
        dirs.push(wd.local.join("Volta").join("bin"));
        dirs.push(home.join("scoop").join("shims"));
        if let Ok(nvm) = std::env::var("NVM_SYMLINK") {
            if !nvm.is_empty() {
                dirs.push(PathBuf::from(nvm));
            }
        }
        dirs.push(wd.pf.join("nodejs"));
    } else {
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
        dirs.push(home.join(".npm-global").join("bin"));
        dirs.push(
            home.join("Library")
                .join("FlyEnv")
                .join("env")
                .join("node")
                .join("bin"),
        );
        dirs.extend(nvm_bin_dirs());
    }
    dirs.into_iter()
        .filter(|d| !d.as_os_str().is_empty())
        .collect()
}

/// Windows 上 npm 装的是 .cmd，原生程序是 .exe，两种都认
fn binary_names(name: &str) -> Vec<String> {
    if IS_WIN {
        vec![format!("{name}.cmd"), format!("{name}.exe"), name.to_string()]
    } else {
        vec![name.to_string()]
    }
}

/// 找一个命令行工具的绝对路径；找不到返回 None。
/// extra_dirs 追加在默认目录之后，给调用方补充本模块不知道的位置。
pub fn find_binary(name: &str, extra_dirs: &[String]) -> Option<String> {
    let names = binary_names(name);
    let mut dirs = bin_dirs();
    for extra in extra_dirs {
        if !extra.trim().is_empty() {
            dirs.push(PathBuf::from(extra));
        }
    }
    for dir in dirs {
        for exe in &names {
            let full = dir.join(exe);
            if full.is_file() {
                return Some(full.to_string_lossy().into_owned());
            }
        }
    }
    None
}

// ============ 各客户端的查找规则 ============

struct CliSpec {
    binary: &'static str,
    extra: fn() -> Vec<PathBuf>,
}

struct AppSpec {
    mac_app: &'static str,
    mac_bundle_id: Option<&'static str>,
    win_exes: &'static [&'static str],
    win_dirs: fn() -> Vec<PathBuf>,
    win_keywords: &'static [&'static str],
}

enum ClientSpec {
    Cli(CliSpec),
    App(AppSpec),
}

fn claude_code_extra() -> Vec<PathBuf> {
    vec![home_dir()
        .join(".claude")
        .join("local")
        .join(if IS_WIN { "claude.exe" } else { "claude" })]
}

fn codex_extra() -> Vec<PathBuf> {
    if !IS_MAC {
        return Vec::new();
    }
    let bundled = "ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex";
    vec![
        PathBuf::from("/Applications").join(bundled),
        home_dir().join("Applications").join(bundled),
    ]
}

fn empty_extra() -> Vec<PathBuf> {
    Vec::new()
}

fn claude_app_dirs() -> Vec<PathBuf> {
    let wd = win_dirs();
    vec![
        wd.local.join("AnthropicClaude"),
        wd.programs.join("Claude"),
    ]
}

fn codex_app_dirs() -> Vec<PathBuf> {
    let wd = win_dirs();
    vec![wd.programs.join("Codex"), wd.pf.join("Codex")]
}

fn cursor_dirs() -> Vec<PathBuf> {
    let wd = win_dirs();
    vec![wd.programs.join("cursor"), wd.pf.join("Cursor")]
}

fn vscode_dirs() -> Vec<PathBuf> {
    let wd = win_dirs();
    vec![
        wd.programs.join("Microsoft VS Code"),
        wd.pf.join("Microsoft VS Code"),
        wd.pf86.join("Microsoft VS Code"),
    ]
}

fn workbuddy_dirs() -> Vec<PathBuf> {
    let wd = win_dirs();
    vec![wd.programs.join("WorkBuddy"), wd.pf.join("WorkBuddy")]
}

fn qoder_dirs() -> Vec<PathBuf> {
    let wd = win_dirs();
    let mut dirs = qoder_launcher_dirs();
    dirs.push(wd.programs.join("Qoder CN"));
    dirs.push(wd.programs.join("qoder-cn"));
    dirs.push(wd.pf.join("Qoder CN"));
    dirs
}

fn zcode_dirs() -> Vec<PathBuf> {
    let wd = win_dirs();
    vec![wd.programs.join("ZCode"), wd.pf.join("ZCode")]
}

fn kimi_dirs() -> Vec<PathBuf> {
    let wd = win_dirs();
    vec![wd.programs.join("Kimi Code"), wd.pf.join("Kimi Code")]
}

fn deepseek_app_dirs() -> Vec<PathBuf> {
    let wd = win_dirs();
    vec![
        wd.programs.join("DeepSeek Harness"),
        wd.programs.join("deepseek-harness"),
        wd.pf.join("DeepSeek Harness"),
    ]
}

fn spec_for(target: &str) -> Option<ClientSpec> {
    match target {
        "claudeCode" => Some(ClientSpec::Cli(CliSpec {
            binary: "claude",
            extra: claude_code_extra,
        })),
        "codex" => Some(ClientSpec::Cli(CliSpec {
            binary: "codex",
            extra: codex_extra,
        })),
        "deepseek" => Some(ClientSpec::Cli(CliSpec {
            binary: "dsh",
            extra: empty_extra,
        })),
        "claudeApp" => Some(ClientSpec::App(AppSpec {
            mac_app: "Claude.app",
            mac_bundle_id: Some("com.anthropic.claudefordesktop"),
            win_exes: &["claude.exe"],
            win_dirs: claude_app_dirs,
            win_keywords: &["Claude"],
        })),
        "codexApp" => Some(ClientSpec::App(AppSpec {
            mac_app: "ChatGPT.app",
            mac_bundle_id: Some("com.openai.codex"),
            win_exes: &["Codex.exe"],
            win_dirs: codex_app_dirs,
            win_keywords: &["Codex"],
        })),
        "cursor" => Some(ClientSpec::App(AppSpec {
            mac_app: "Cursor.app",
            mac_bundle_id: Some("com.todesktop.230313mzl4w4u92"),
            win_exes: &["Cursor.exe"],
            win_dirs: cursor_dirs,
            win_keywords: &["Cursor"],
        })),
        "vscode" => Some(ClientSpec::App(AppSpec {
            mac_app: "Visual Studio Code.app",
            mac_bundle_id: Some("com.microsoft.VSCode"),
            win_exes: &["Code.exe"],
            win_dirs: vscode_dirs,
            win_keywords: &["Visual Studio Code"],
        })),
        "workbuddy" => Some(ClientSpec::App(AppSpec {
            mac_app: "WorkBuddy.app",
            mac_bundle_id: Some("com.tencent.workbuddy.mac"),
            win_exes: &["WorkBuddy.exe"],
            win_dirs: workbuddy_dirs,
            win_keywords: &["WorkBuddy"],
        })),
        "qoder" => Some(ClientSpec::App(AppSpec {
            mac_app: "Qoder CN.app",
            mac_bundle_id: Some("com.qodercn.app"),
            win_exes: &["Qoder CN.exe", "QoderCN.exe"],
            win_dirs: qoder_dirs,
            win_keywords: &["Qoder CN", "QoderCN"],
        })),
        "zcode" => Some(ClientSpec::App(AppSpec {
            mac_app: "ZCode.app",
            mac_bundle_id: Some("dev.zcode.app"),
            win_exes: &["ZCode.exe"],
            win_dirs: zcode_dirs,
            win_keywords: &["ZCode"],
        })),
        "kimi" => Some(ClientSpec::App(AppSpec {
            mac_app: "Kimi Code.app",
            mac_bundle_id: Some("com.kimi.code.desktop"),
            win_exes: &["Kimi Code.exe"],
            win_dirs: kimi_dirs,
            win_keywords: &["Kimi Code"],
        })),
        "deepseekApp" => Some(ClientSpec::App(AppSpec {
            mac_app: "DeepSeek Harness.app",
            mac_bundle_id: None,
            win_exes: &["DeepSeek Harness.exe", "deepseek-harness.exe"],
            win_dirs: deepseek_app_dirs,
            win_keywords: &["DeepSeek Harness"],
        })),
        _ => None,
    }
}

/// 界面上的叫法：没找到时告诉用户缺的是哪个文件
pub(crate) fn install_label(target: &str) -> String {
    match spec_for(target) {
        Some(ClientSpec::Cli(spec)) => format!("{} 命令", spec.binary),
        Some(ClientSpec::App(spec)) => {
            if IS_WIN {
                spec.win_exes[0].to_string()
            } else {
                spec.mac_app.to_string()
            }
        }
        None => target.to_string(),
    }
}

// ============ macOS ============

fn mac_app_dirs() -> Vec<PathBuf> {
    vec![
        PathBuf::from("/Applications"),
        home_dir().join("Applications"),
        PathBuf::from("/Applications/Setapp"),
    ]
}

async fn bundle_id_of(app_path: &Path) -> String {
    let plist = app_path.join("Contents").join("Info.plist");
    let plist_str = plist.to_string_lossy().into_owned();
    run_quiet(
        "plutil",
        &["-extract", "CFBundleIdentifier", "raw", "-o", "-", &plist_str],
        3_000,
    )
    .await
    .trim()
    .to_string()
}

async fn spotlight(app_name: &str, bundle_id: Option<&str>) -> Option<String> {
    let query = match bundle_id {
        Some(id) => format!("kMDItemCFBundleIdentifier == '{id}'"),
        None => format!(
            "kMDItemContentType == 'com.apple.application-bundle' && kMDItemFSName == '{app_name}'"
        ),
    };
    let out = run_quiet("mdfind", &[&query], 4_000).await;
    for line in out.lines() {
        let trimmed = line.trim();
        if trimmed.ends_with(".app")
            && !trimmed.contains("/.Trash/")
            && !trimmed.contains(".app/Contents/")
            && Path::new(trimmed).exists()
        {
            return Some(trimmed.to_string());
        }
    }
    None
}

async fn locate_mac_app(app_name: &str, bundle_id: Option<&str>) -> Option<String> {
    for dir in mac_app_dirs() {
        let full = dir.join(app_name);
        if full.exists() {
            return Some(full.to_string_lossy().into_owned());
        }
    }
    spotlight(app_name, bundle_id).await
}

// ============ Windows ============

fn exe_in(dir: &Path, names: &[&str]) -> Option<String> {
    if dir.as_os_str().is_empty() || !dir.exists() {
        return None;
    }
    let lower: Vec<String> = names.iter().map(|n| n.to_lowercase()).collect();
    let scan = |d: &Path| -> Option<String> {
        let rd = std::fs::read_dir(d).ok()?;
        for entry in rd.filter_map(|e| e.ok()) {
            let fname = entry.file_name().to_string_lossy().into_owned();
            if lower.contains(&fname.to_lowercase()) {
                return Some(entry.path().to_string_lossy().into_owned());
            }
        }
        None
    };

    if let Some(hit) = scan(dir) {
        return Some(hit);
    }

    if let Ok(rd) = std::fs::read_dir(dir) {
        let mut subs: Vec<String> = rd
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|f| f == "app" || f.starts_with("app-"))
            .collect();
        subs.sort();
        subs.reverse();
        for sub in subs {
            if let Some(hit) = scan(&dir.join(sub)) {
                return Some(hit);
            }
        }
    }

    let versions = dir.join(".qoder-versions");
    if let Ok(rd) = std::fs::read_dir(&versions) {
        let mut subs: Vec<String> = rd
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        subs.sort();
        subs.reverse();
        for sub in subs {
            if let Some(hit) = scan(&versions.join(sub)) {
                return Some(hit);
            }
        }
    }

    None
}

#[derive(Debug, Clone, Deserialize)]
struct WinInstallEntry {
    #[serde(rename = "DisplayName")]
    display_name: Option<String>,
    #[serde(rename = "InstallLocation")]
    install_location: Option<String>,
    #[serde(rename = "DisplayIcon")]
    display_icon: Option<String>,
}

static WIN_ENTRIES_CACHE: OnceLock<Mutex<Option<(Instant, Vec<WinInstallEntry>)>>> = OnceLock::new();
const WIN_CACHE_TTL: Duration = Duration::from_secs(30);

const WIN_QUERY: &str = concat!(
    "[Console]::OutputEncoding=[Text.Encoding]::UTF8; ",
    "$ErrorActionPreference='SilentlyContinue'; ",
    "$u = Get-ItemProperty 'HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\*','HKLM:\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\*','HKLM:\\Software\\WOW6432Node\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\*' | Where-Object { $_.DisplayName } | Select-Object DisplayName,InstallLocation,DisplayIcon; ",
    "$a = Get-AppxPackage | Select-Object @{n='DisplayName';e={$_.Name}},InstallLocation; ",
    "@($u) + @($a) | ConvertTo-Json -Compress"
);

/// 丢掉安装检测的缓存，下一次检测重新查注册表与 MSIX 包
pub fn reset_install_cache() {
    if let Some(lock) = WIN_ENTRIES_CACHE.get() {
        if let Ok(mut guard) = lock.lock() {
            *guard = None;
        }
    }
}

async fn win_entries() -> Vec<WinInstallEntry> {
    let lock = WIN_ENTRIES_CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = lock.lock() {
        if let Some((at, entries)) = guard.as_ref() {
            if at.elapsed() < WIN_CACHE_TTL {
                return entries.clone();
            }
        }
    }

    let out = run_quiet(
        "powershell.exe",
        &["-NoProfile", "-NonInteractive", "-Command", WIN_QUERY],
        15_000,
    )
    .await;
    let trimmed = out.trim();
    let entries: Vec<WinInstallEntry> = if trimmed.is_empty() {
        Vec::new()
    } else if let Ok(list) = serde_json::from_str::<Vec<WinInstallEntry>>(trimmed) {
        list
    } else if let Ok(single) = serde_json::from_str::<WinInstallEntry>(trimmed) {
        vec![single]
    } else {
        Vec::new()
    };

    if let Ok(mut guard) = lock.lock() {
        *guard = Some((Instant::now(), entries.clone()));
    }
    entries
}

/// DisplayIcon 形如 "C:\x\Code.exe",0：去掉引号和图标下标
fn icon_dir(icon: Option<&str>) -> Option<PathBuf> {
    let raw = icon?.replace('"', "");
    let trimmed = raw.trim();
    let stripped = match trimmed.rfind(',') {
        Some(idx) => {
            let tail = trimmed[idx + 1..].trim();
            let rest = tail.strip_prefix('-').unwrap_or(tail);
            if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
                trimmed[..idx].trim()
            } else {
                trimmed
            }
        }
        None => trimmed,
    };
    if stripped.is_empty() {
        return None;
    }
    Path::new(stripped).parent().map(|p| p.to_path_buf())
}

async fn locate_win_app(
    dirs: &[PathBuf],
    exes: &[&str],
    keywords: &[&str],
) -> Option<String> {
    for dir in dirs {
        if let Some(hit) = exe_in(dir, exes) {
            return Some(hit);
        }
    }
    let kw_lower: Vec<String> = keywords.iter().map(|k| k.to_lowercase()).collect();
    for entry in win_entries().await {
        let name = entry
            .display_name
            .as_deref()
            .unwrap_or("")
            .to_lowercase();
        let compact: String = name.chars().filter(|c| !c.is_whitespace()).collect();
        let matched = kw_lower.iter().any(|k| {
            let k_compact: String = k.chars().filter(|c| !c.is_whitespace()).collect();
            name.contains(k) || compact.contains(&k_compact)
        });
        if !matched {
            continue;
        }
        if let Some(loc) = entry.install_location.as_deref() {
            if let Some(hit) = exe_in(Path::new(loc), exes) {
                return Some(hit);
            }
        }
        if let Some(dir) = icon_dir(entry.display_icon.as_deref()) {
            if let Some(hit) = exe_in(&dir, exes) {
                return Some(hit);
            }
        }
    }
    None
}

// ============ 对外 ============

fn custom_path(target: &str) -> Option<String> {
    let saved = get_proxy_client_paths().get(target).cloned()?;
    if !saved.is_empty() && Path::new(&saved).exists() {
        Some(saved)
    } else {
        None
    }
}

/// 同步版，只查手动指定与默认位置；给同步调用点（拼启动命令）用
pub(crate) fn locate_cli_sync(target: &str) -> InstallLocation {
    if let Some(custom) = custom_path(target) {
        return InstallLocation {
            path: Some(custom),
            custom: true,
        };
    }
    let Some(ClientSpec::Cli(spec)) = spec_for(target) else {
        return InstallLocation {
            path: None,
            custom: false,
        };
    };
    let found = find_binary(spec.binary, &[]).or_else(|| {
        (spec.extra)()
            .into_iter()
            .find(|file| file.is_file())
            .map(|p| p.to_string_lossy().into_owned())
    });
    InstallLocation {
        path: found,
        custom: false,
    }
}

/// 按任意图形应用规则查找（例如 Kiro Crew 桌面版 / Kiro IDE）。
pub async fn locate_app(spec: &AppLocateSpec) -> Option<String> {
    if IS_MAC {
        let app = spec.mac_app?;
        return locate_mac_app(app, None).await;
    }
    if IS_WIN {
        return locate_win_app(&spec.win_dirs, spec.win_exes, spec.win_keywords).await;
    }
    None
}

pub(crate) async fn locate_client(target: &str) -> InstallLocation {
    let Some(spec) = spec_for(target) else {
        return InstallLocation {
            path: None,
            custom: false,
        };
    };
    match spec {
        ClientSpec::Cli(_) => locate_cli_sync(target),
        ClientSpec::App(app) => {
            if let Some(custom) = custom_path(target) {
                return InstallLocation {
                    path: Some(custom),
                    custom: true,
                };
            }
            if IS_MAC {
                return InstallLocation {
                    path: locate_mac_app(app.mac_app, app.mac_bundle_id).await,
                    custom: false,
                };
            }
            if IS_WIN {
                let dirs = (app.win_dirs)();
                return InstallLocation {
                    path: locate_win_app(&dirs, app.win_exes, app.win_keywords).await,
                    custom: false,
                };
            }
            InstallLocation {
                path: None,
                custom: false,
            }
        }
    }
}

/// 选择文件对话框的参数：按平台和目标类型给
pub fn pick_dialog_options(target: &str) -> PickDialogSpec {
    match spec_for(target) {
        Some(ClientSpec::Cli(spec)) => PickDialogSpec {
            title: format!("选择 {} 可执行文件", spec.binary),
            default_path: None,
            filters: if IS_WIN {
                vec![(
                    "可执行文件".to_string(),
                    vec!["exe".to_string(), "cmd".to_string(), "bat".to_string()],
                )]
            } else {
                Vec::new()
            },
            directory: false,
        },
        Some(ClientSpec::App(spec)) if IS_MAC => PickDialogSpec {
            title: format!("选择 {}", spec.mac_app),
            default_path: Some("/Applications".to_string()),
            filters: vec![("应用程序".to_string(), vec!["app".to_string()])],
            directory: false,
        },
        Some(ClientSpec::App(spec)) => PickDialogSpec {
            title: format!("选择 {} 所在的安装目录", spec.win_exes[0]),
            default_path: None,
            filters: Vec::new(),
            directory: true,
        },
        None => PickDialogSpec {
            title: format!("选择 {target}"),
            default_path: None,
            filters: Vec::new(),
            directory: false,
        },
    }
}

/// 校验用户选的位置并存下来。选错了直接报错，不存。
pub async fn save_custom_path(target: &str, picked: &str) -> Result<(), String> {
    let spec = spec_for(target).ok_or_else(|| format!("未知的客户端目标：{target}"))?;
    let picked_path = Path::new(picked);
    if !picked_path.exists() {
        return Err("选择的位置不存在".to_string());
    }
    let is_dir = picked_path.is_dir();

    let resolved: String = match spec {
        ClientSpec::Cli(cli) => {
            let names = binary_names(cli.binary);
            let names_ref: Vec<&str> = names.iter().map(String::as_str).collect();
            let hit = if is_dir {
                exe_in(picked_path, &names_ref)
            } else {
                let base = picked_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_lowercase();
                if names.iter().any(|n| n.to_lowercase() == base) || base.starts_with(cli.binary)
                {
                    Some(picked.to_string())
                } else {
                    None
                }
            };
            hit.ok_or_else(|| format!("没有在所选位置找到 {} 可执行文件", cli.binary))?
        }
        ClientSpec::App(app) if IS_MAC => {
            if !picked.ends_with(".app") {
                return Err("请选择一个 .app 应用".to_string());
            }
            if let Some(expected_id) = app.mac_bundle_id {
                let id = bundle_id_of(picked_path).await;
                if !id.is_empty() && id != expected_id {
                    let short = app.mac_app.strip_suffix(".app").unwrap_or(app.mac_app);
                    return Err(format!("选择的不是 {short}（bundle id 为 {id}）"));
                }
            }
            picked.to_string()
        }
        ClientSpec::App(app) => {
            let hit = if is_dir {
                exe_in(picked_path, app.win_exes)
            } else {
                let base = picked_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_lowercase();
                if app.win_exes.iter().any(|n| n.to_lowercase() == base) {
                    Some(picked.to_string())
                } else {
                    None
                }
            };
            hit.ok_or_else(|| format!("没有在所选目录里找到 {}", app.win_exes[0]))?
        }
    };

    set_proxy_client_path(target, Some(resolved));
    Ok(())
}

pub fn clear_custom_path(target: &str) {
    set_proxy_client_path(target, None);
}
